//! Merge cumulative snapshots by request identity across SSE, message history and final results.
use super::*;
use crate::provider_execution::compaction::{Progress, TokenBreakdown};
use std::collections::HashMap;

pub(super) async fn opening(state: &mut Turn<'_>, limit: Option<u64>) -> Result {
    if let Some(limit) = limit {
        state
            .compaction
            .record_usage(None, Some(limit), Default::default());
        state.publish_usage(false).await?;
        state.evaluate_budget(None)?;
    }
    Ok(())
}

fn inclusive(mut tokens: TokenBreakdown) -> TokenBreakdown {
    // OpenCode reports five disjoint counts. Cache and reasoning are subsets in our contract.
    tokens.input_tokens = tokens
        .input_tokens
        .and_then(|n| n.checked_add(tokens.cached_input_tokens.unwrap_or(0)))
        .and_then(|n| n.checked_add(tokens.cache_creation_tokens.unwrap_or(0)));
    tokens.output_tokens = tokens
        .output_tokens
        .and_then(|n| n.checked_add(tokens.reasoning_output_tokens.unwrap_or(0)));
    tokens
}

pub(super) fn breakdown(tokens: &Value) -> TokenBreakdown {
    inclusive(TokenBreakdown::parse(tokens))
}

#[derive(Default)]
struct Snapshot {
    raw: TokenBreakdown,
    cost: Option<f64>,
}

#[derive(Default)]
pub(super) struct Requests {
    seen: HashMap<String, Snapshot>,
    latest: Option<String>,
    totals: TokenBreakdown,
    cost: f64,
}

impl Requests {
    pub(super) fn capture(&mut self, progress: &mut Progress, info: &Value) -> bool {
        let step = &info["step"];
        let tokens = info.get("tokens").unwrap_or(&step["tokens"]);
        let limit = catalog::limit(info).or_else(|| catalog::limit(step));
        let id = [
            &step["id"],
            &info["stepID"],
            &info["stepId"],
            &info["assistantMessageID"],
            &info["id"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|s| !s.is_empty());
        let mut raw = TokenBreakdown::parse(tokens);
        let mut used = step_tokens(tokens).or_else(|| tokens["total"].as_u64());
        if raw == TokenBreakdown::default() && used.is_none() {
            progress.record_usage(None, limit, Default::default());
            return limit.is_some();
        }
        if let Some(id) = id {
            if id.len() > 1024 || (self.seen.len() >= 16_384 && !self.seen.contains_key(id)) {
                tracing::warn!("OpenCode usage identifier limit exceeded");
                return false;
            }
            if !self.seen.contains_key(id) {
                self.latest = Some(id.to_owned());
            }
            let entry = self.seen.entry(id.to_owned()).or_default();
            let previous = entry.raw;
            entry.raw.merge(raw);
            raw = entry.raw;
            // Replace only this request's contribution, including sparse updates.
            for (total, old, new) in [
                (
                    &mut self.totals.input_tokens,
                    previous.input_tokens,
                    raw.input_tokens,
                ),
                (
                    &mut self.totals.output_tokens,
                    previous.output_tokens,
                    raw.output_tokens,
                ),
                (
                    &mut self.totals.cached_input_tokens,
                    previous.cached_input_tokens,
                    raw.cached_input_tokens,
                ),
                (
                    &mut self.totals.cache_creation_tokens,
                    previous.cache_creation_tokens,
                    raw.cache_creation_tokens,
                ),
                (
                    &mut self.totals.reasoning_output_tokens,
                    previous.reasoning_output_tokens,
                    raw.reasoning_output_tokens,
                ),
            ] {
                if let Some(n) = new {
                    *total = Some(
                        total
                            .unwrap_or_default()
                            .saturating_sub(old.unwrap_or_default())
                            .saturating_add(n),
                    );
                }
            }
            if let Some(cost) = info
                .get("cost")
                .unwrap_or(&step["cost"])
                .as_f64()
                .filter(|n| n.is_finite() && (*n > 0. || (*n == 0. && entry.cost.is_none())))
            {
                self.cost += cost - entry.cost.replace(cost).unwrap_or_default();
                progress.record_cost(Some(self.cost), None);
            }
            progress.record_turn_usage(inclusive(self.totals));
            if self.latest.as_deref() != Some(id) {
                return true;
            }
        } else if !self.seen.is_empty() {
            // Unidentified execution totals can cover multiple steps.
            progress.record_usage(None, limit, Default::default());
            return limit.is_some();
        }
        let details = inclusive(raw);
        if let (Some(input), Some(output)) = (details.input_tokens, details.output_tokens) {
            used = input.checked_add(output).or(used);
        }
        if used.is_some_and(|n| n > 0) {
            progress.reset_breakdown();
        }
        progress.record_usage(used, limit, details);
        true
    }

    pub(super) fn final_message(&mut self, progress: &mut Progress, info: &Value) {
        let id = info["id"].as_str();
        self.latest = id.map(str::to_owned);
        if !info["tokens"].is_object()
            && let Some(entry) = id.and_then(|key| self.seen.get(key))
        {
            // The sync result may be sparser than the preceding SSE/list snapshot.
            let details = inclusive(entry.raw);
            if let (Some(input), Some(output)) = (details.input_tokens, details.output_tokens) {
                progress.reset_breakdown();
                progress.record_usage(input.checked_add(output), catalog::limit(info), details);
            }
            return;
        }
        self.capture(progress, info);
    }

    pub(super) fn terminal(&mut self, progress: &mut Progress, data: &Value) {
        // A terminal execution id does not identify a new step.
        if self.seen.is_empty()
            || data["step"].is_object()
            || data["stepID"].is_string()
            || data["assistantMessageID"].is_string()
        {
            self.capture(progress, data);
        } else {
            progress.record_usage(None, catalog::limit(data), Default::default());
        }
    }

    pub(super) async fn record(&mut self, state: &mut Turn<'_>, info: &Value) -> Result {
        if self.capture(&mut state.compaction, info) {
            state.publish_usage(false).await?;
            state.evaluate_budget(None)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumed_history_reconciles_sse_and_result_without_importing_prior_usage() {
        let before = json!([{"info":{"id":"old","sessionID":"s","role":"assistant"}}]);
        let first = json!({"id":"a","sessionID":"s","role":"assistant","cost":0.25,
            "tokens":{"input":10,"output":2,"reasoning":3,"cache":{"read":4,"write":5}}});
        let last = json!({"id":"b","sessionID":"s","role":"assistant","cost":0.5,
            "tokens":{"input":20,"output":7}});
        let history = json!([
            before[0], {"info":first}, {"info":first},
            {"info":{"id":"x","sessionID":"other","role":"assistant","tokens":{"input":901}}},
            {"info":{"id":"c","sessionID":"s","role":"assistant","summary":true,"tokens":{"input":902}}},
            {"info":last}, {"info":{"id":"future","sessionID":"s","role":"assistant","tokens":{"input":903}}}
        ]);
        let mut usage = Requests::default();
        let mut p = Progress::default();
        usage.capture(&mut p, &last);
        for info in v1::new_assistants(&before, &history, "s", "b") {
            usage.capture(&mut p, info);
        }
        usage.final_message(&mut p, &json!({"id":"b"}));
        assert_eq!(p.used, Some(27));
        usage.final_message(&mut p, &last);
        assert_eq!(
            p.usage(&Value::Null),
            json!({"usedTokens":27,"inputTokens":20,"outputTokens":7})
        );
        let totals = p.turn_usage();
        assert_eq!(totals["inputTokens"], 39);
        assert_eq!(totals["outputTokens"], 12);
        assert_eq!(totals["reasoningTokens"], 3);
        assert_eq!(totals["cachedInputTokens"], 4);
        assert_eq!(totals["cacheCreationTokens"], 5);
        assert_eq!(totals["totalCostUsd"], 0.75);
    }

    #[test]
    fn step_revisions_and_cancel_drain_keep_latest_context() -> Result {
        let mut reply = Reply::default();
        reply.observe("session.execution.started", &json!({"executionID":"exe"}))?;
        let mut p = Progress::default();
        for data in [
            json!({"step":{"id":"first","tokens":{"input":10,"output":5}}}),
            json!({"stepID":"first","tokens":{"output":6,"cache":{"read":2}}}),
            json!({"assistantMessageID":"last","tokens":{"input":30,"output":7}}),
            json!({"stepID":"first","tokens":{"input":12}}),
        ] {
            reply.usage.capture(&mut p, &data);
        }
        assert_eq!(p.used, Some(37));
        let step = json!({"type":"session.step.ended","data":{"sessionID":"s",
            "assistantMessageID":"last","tokens":{"input":30,"output":8}}});
        assert!(!reply.drain_event("s", "current", true, &step, &mut p));
        assert!(!reply.drain_event("s", "current", true, &step, &mut p));
        let end = json!({"type":"session.execution.interrupted","data":{"sessionID":"s","id":"exe",
            "tokens":{"input":44,"output":14}}});
        assert!(reply.drain_event("s", "current", true, &end, &mut p));
        assert_eq!(p.used, Some(38));
        assert_eq!(p.turn_usage()["inputTokens"], 44);
        assert_eq!(p.turn_usage()["outputTokens"], 14);
        Ok(())
    }
}
