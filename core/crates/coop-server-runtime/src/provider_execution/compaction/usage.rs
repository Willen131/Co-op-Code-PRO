//! The latest context size is independent of cumulative processing costs.
use super::Progress;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const USAGE_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct TokenBreakdown {
    pub input_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_output_tokens: Option<u64>,
}

impl TokenBreakdown {
    pub(crate) fn parse(data: &Value) -> Self {
        let count = |names: &[&str]| names.iter().find_map(|name| data[*name].as_u64());
        Self {
            input_tokens: count(&["inputTokens", "input_tokens", "input", "prompt_tokens"]),
            cached_input_tokens: count(&[
                "cachedInputTokens",
                "cached_input_tokens",
                "cacheRead",
                "cache_read_input_tokens",
            ])
            .or_else(|| data["cache"]["read"].as_u64()),
            cache_creation_tokens: count(&[
                "cacheCreationTokens",
                "cache_creation_input_tokens",
                "cacheWrite",
            ])
            .or_else(|| data["cache"]["write"].as_u64()),
            output_tokens: count(&[
                "outputTokens",
                "output_tokens",
                "output",
                "completion_tokens",
            ]),
            reasoning_output_tokens: count(&[
                "reasoningOutputTokens",
                "reasoning_output_tokens",
                "reasoningTokens",
                "reasoning",
            ]),
        }
    }

    pub(crate) fn merge(&mut self, next: Self) {
        let keep = |old: Option<u64>, new: Option<u64>| new.filter(|v| *v > 0).or(old).or(new);
        self.input_tokens = keep(self.input_tokens, next.input_tokens);
        self.cached_input_tokens = keep(self.cached_input_tokens, next.cached_input_tokens);
        self.cache_creation_tokens = keep(self.cache_creation_tokens, next.cache_creation_tokens);
        self.output_tokens = keep(self.output_tokens, next.output_tokens);
        self.reasoning_output_tokens =
            keep(self.reasoning_output_tokens, next.reasoning_output_tokens);
    }

    pub(super) fn write(self, usage: &mut Value) {
        for (key, n) in [
            ("inputTokens", self.input_tokens),
            ("cachedInputTokens", self.cached_input_tokens),
            ("cacheCreationTokens", self.cache_creation_tokens),
            ("outputTokens", self.output_tokens),
            ("reasoningOutputTokens", self.reasoning_output_tokens),
        ] {
            if let Some(n) = n {
                usage[key] = json!(n);
            }
        }
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct Reading {
    ledger: super::ledger::Ledger,
    used: Option<u64>,
    estimate: Option<u64>,
    limit: Option<u64>,
    breakdown: TokenBreakdown,
    generation: usize,
}

impl Progress {
    pub(crate) fn record_usage(
        &mut self,
        used: Option<u64>,
        limit: Option<u64>,
        breakdown: TokenBreakdown,
    ) {
        self.used = used.filter(|v| *v > 0).or(self.used);
        self.limit = limit.filter(|v| *v > 0).or(self.limit);
        self.breakdown.merge(breakdown);
    }

    pub(crate) fn has_usage(&self) -> bool {
        self.has_turn_usage() || self.used.or(self.estimate).or(self.limit).is_some()
    }

    pub(crate) fn due(&self, force: bool) -> Option<Reading> {
        if !self.has_usage() {
            return None;
        }
        let reading = Reading {
            ledger: self.ledger.clone(),
            used: self.used,
            estimate: self.estimate,
            limit: self.limit,
            breakdown: self.breakdown,
            generation: self.index,
        };
        if let Some((at, last)) = &self.published {
            // A catalog limit or estimate must not delay the first measured frame.
            let first_measurement = last.used.is_none() && reading.used.is_some();
            if reading == *last || (!force && !first_measurement && at.elapsed() < USAGE_INTERVAL) {
                return None;
            }
        }
        Some(reading)
    }

    pub(crate) fn mark_published(&mut self, reading: Reading) {
        self.published = Some((Instant::now(), reading));
    }

    pub fn usage(&self, old: &Value) -> Value {
        // A limit by itself cannot satisfy ThreadTokenUsageSnapshot's required usedTokens.
        // A confirmed compaction invalidates the pre-compaction reading even if its cap is known.
        let mut usage = match self.used.or(self.estimate) {
            Some(used) => {
                let mut value = json!({"usedTokens":used});
                if self.used.is_none() {
                    value["estimated"] = json!(true);
                }
                for key in [
                    "autoCompactThreshold",
                    "autoCompactThresholdSource",
                    "compactsAutomatically",
                ] {
                    if let Some(v) = old.get(key) {
                        value[key] = v.clone();
                    }
                }
                value
            }
            None if !self.completed && old["usedTokens"].is_u64() => old.clone(),
            None => return Value::Null,
        };
        if let Some(limit) = self
            .limit
            .filter(|n| *n > 0)
            .or_else(|| old["maxTokens"].as_u64().filter(|v| *v > 0))
        {
            usage["maxTokens"] = json!(limit);
        }
        if self.used.is_some() {
            self.breakdown.write(&mut usage);
        }
        usage
    }

    pub(crate) fn token_usage(&self, now: &str) -> Option<Value> {
        let mut usage = self.usage(&Value::Null);
        if usage.is_null() {
            return None;
        }
        usage["updatedAt"] = json!(now);
        self.ledger.write_cost(&mut usage);
        if let Some(totals) = self.ledger.main {
            totals.write(&mut usage);
        }
        Some(usage)
    }

    // This patch is internal to the writer. A cap-only update needs the latest
    // committed usedTokens before it can become a valid wire snapshot.
    pub(crate) fn context_patch(&self) -> Value {
        let mut usage = self.usage(&Value::Null);
        if usage.is_null() && !self.completed {
            usage = json!({});
            if let Some(limit) = self.limit.filter(|n| *n > 0) {
                usage["maxTokens"] = json!(limit);
            }
        }
        usage
    }

    pub(crate) fn update_thread(&self, provider: &mut Value, model: Option<&str>) {
        let old = &provider["contextUsage"];
        let same_model = old["model"].as_str().zip(model).is_none_or(|(a, b)| a == b);
        let mut usage = self.usage(if same_model { old } else { &Value::Null });
        if !usage.is_null() {
            if let Some(model) = model
                && self.used.or(self.estimate).is_some()
            {
                usage["model"] = json!(model);
            }
            provider["contextUsage"] = usage;
            if let Some(fields) = provider.as_object_mut() {
                fields.remove("postCompactionPending");
            }
        } else if self.completed {
            provider["contextUsage"] = Value::Null;
            provider["postCompactionPending"] = json!(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_measurement_is_immediate_after_window_discovery() -> Result<(), &'static str> {
        let mut progress = Progress::default();
        progress.record_usage(None, Some(4096), TokenBreakdown::default());
        let opening = progress.due(false).ok_or("missing window")?;
        progress.mark_published(opening);
        progress.record_usage(Some(102), None, TokenBreakdown::default());
        let first = progress.due(false).ok_or("throttled first measurement")?;
        progress.mark_published(first);
        progress.record_usage(Some(103), None, TokenBreakdown::default());
        assert!(progress.due(false).is_none());
        Ok(())
    }

    #[test]
    fn sparse_frames_preserve_counts_and_throttle_only_distinct_snapshots()
    -> Result<(), &'static str> {
        let mut progress = Progress::default();
        let breakdown = TokenBreakdown::parse(&json!({"input":110,"output":10,"cacheRead":7}));
        progress.record_usage(Some(120), Some(300), breakdown);
        let first = progress.due(false).ok_or("missing initial usage")?;
        progress.mark_published(first);
        progress.record_usage(Some(0), Some(0), TokenBreakdown::default());
        assert!(progress.due(true).is_none());
        progress.record_usage(None, None, TokenBreakdown::parse(&json!({"reasoning": 5})));
        assert!(progress.due(false).is_none());
        assert!(progress.due(true).is_some());
        assert_eq!(
            progress.token_usage("now"),
            Some(json!({
                "usedTokens":120,"maxTokens":300,"inputTokens":110,"outputTokens":10,
                "cachedInputTokens":7,"reasoningOutputTokens":5,"updatedAt":"now"
            }))
        );
        Ok(())
    }

    #[test]
    fn different_model_does_not_inherit_window_or_previous_details() {
        let mut progress = Progress::default();
        progress.record_usage(Some(12), None, TokenBreakdown::default());
        let mut thread = json!({"contextUsage":{"model":"before","maxTokens":4096,"usedTokens":92,"outputTokens":50}});
        progress.update_thread(&mut thread, Some("after"));
        assert_eq!(
            thread["contextUsage"],
            json!({"model":"after","usedTokens":12})
        );
    }

    #[test]
    fn limit_only_does_not_revive_pre_compaction_measurements() {
        let mut progress = Progress::default();
        progress.record_usage(None, Some(800), TokenBreakdown::default());
        let old = json!({"usedTokens":400, "maxTokens":700});
        assert_eq!(
            progress.usage(&old),
            json!({"usedTokens":400,"maxTokens":800})
        );
        progress.finish("codex", &json!({}));
        assert_eq!(progress.usage(&old), Value::Null);
        progress.record_usage(Some(90), None, TokenBreakdown::default());
        assert_eq!(
            progress.usage(&old),
            json!({"usedTokens":90,"maxTokens":800})
        );
    }
}
