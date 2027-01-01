//! Provider-wide cumulative counters. Replayed snapshots replace or fill fields,
//! only independently identified requests and confirmed compactions may be summed.
use super::{Progress, TokenBreakdown, Value, json};

#[derive(Default, Clone, PartialEq)]
pub(crate) struct Ledger {
    pub main: Option<TokenBreakdown>,
    pub other: Option<TokenBreakdown>,
    pub has_subagents: bool,
    pub compact: Option<TokenBreakdown>,
    pub models: Vec<String>,
    cost: Option<f64>,
    duration: Option<u64>,
}

impl TokenBreakdown {
    pub(crate) fn plus(self, other: Self) -> Self {
        let sum = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            _ => a.or(b),
        };
        Self {
            input_tokens: sum(self.input_tokens, other.input_tokens),
            cached_input_tokens: sum(self.cached_input_tokens, other.cached_input_tokens),
            cache_creation_tokens: sum(self.cache_creation_tokens, other.cache_creation_tokens),
            output_tokens: sum(self.output_tokens, other.output_tokens),
            reasoning_output_tokens: sum(
                self.reasoning_output_tokens,
                other.reasoning_output_tokens,
            ),
        }
    }

    fn pair(self) -> Option<Value> {
        Some(json!({"inputTokens":self.input_tokens?,"outputTokens":self.output_tokens?}))
    }
}

impl Ledger {
    pub(super) fn write_cost(&self, usage: &mut Value) {
        if let Some(usd) = self.cost {
            usage["totalCostUsd"] = json!(usd);
        }
        if let Some(duration) = self.duration {
            usage["durationMs"] = json!(duration);
        }
    }
    pub(crate) fn add_compaction(&mut self, usage: TokenBreakdown) {
        self.compact = Some(self.compact.unwrap_or_default().plus(usage));
    }
}

impl Progress {
    pub(crate) fn record_turn_usage(&mut self, totals: TokenBreakdown) {
        self.ledger.main.get_or_insert_default().merge(totals);
    }

    pub(crate) fn record_cost(&mut self, usd: Option<f64>, duration_ms: Option<u64>) {
        self.ledger.cost = usd
            .filter(|v| v.is_finite() && *v >= 0.)
            .or(self.ledger.cost);
        self.ledger.duration = duration_ms.or(self.ledger.duration);
    }

    pub(crate) fn has_turn_usage(&self) -> bool {
        self.ledger != Ledger::default() || self.breakdown != TokenBreakdown::default()
    }

    pub(crate) fn turn_usage(&self) -> Value {
        let ledger = &self.ledger;
        let totals = ledger.main.unwrap_or(self.breakdown);
        let status = if totals.input_tokens.is_some() && totals.output_tokens.is_some() {
            "complete"
        } else if totals == TokenBreakdown::default() {
            "unavailable"
        } else {
            "partial"
        };
        let mut usage = json!({"usageScope":"main_agent","usageStatus":status,"hasSubagents":ledger.has_subagents || ledger.other.is_some()});
        totals.write(&mut usage);
        if let Some(reasoning) = totals.reasoning_output_tokens {
            if let Some(map) = usage.as_object_mut() {
                map.remove("reasoningOutputTokens");
            }
            usage["reasoningTokens"] = json!(reasoning);
        }
        if let Some(child) = ledger.other.and_then(TokenBreakdown::pair) {
            usage["otherUsage"] = child;
        }
        if let Some(compact) = ledger.compact
            && let Some(mut cost) = compact.pair()
        {
            TokenBreakdown {
                reasoning_output_tokens: None,
                ..compact
            }
            .write(&mut cost);
            usage["compactionUsage"] = cost;
        }
        ledger.write_cost(&mut usage);
        if !ledger.models.is_empty() {
            usage["models"] = json!(ledger.models);
        }
        usage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_do_not_accumulate_or_reuse_pre_compaction_details() {
        let mut meter = Progress::default();
        let totals = TokenBreakdown::parse(&json!({"input":180,"output":30,"reasoning":10}));
        meter.record_usage(
            Some(130),
            Some(4096),
            TokenBreakdown::parse(&json!({"input":100,"output":30})),
        );
        meter.record_turn_usage(totals);
        meter.record_turn_usage(totals);
        meter.record_cost(Some(-1.), None);
        meter.finish("claudeAgent", &json!({"post_tokens":10}));
        assert_eq!(
            meter.usage(&Value::Null),
            json!({"usedTokens":10,"maxTokens":4096})
        );
        assert_eq!(
            meter.turn_usage(),
            json!({"usageScope":"main_agent","usageStatus":"complete","hasSubagents":false,"inputTokens":180,"outputTokens":30,"reasoningTokens":10})
        );
    }

    #[test]
    fn sparse_output_only_does_not_establish_context() {
        let mut meter = Progress::default();
        meter.record_usage(None, None, TokenBreakdown::parse(&json!({"output":16})));
        assert_eq!(meter.context_patch(), json!({}));
        assert_eq!(meter.token_usage("now"), None);
        assert_eq!(
            meter.turn_usage(),
            json!({"usageScope":"main_agent","usageStatus":"partial","hasSubagents":false,"outputTokens":16})
        );
    }
}
