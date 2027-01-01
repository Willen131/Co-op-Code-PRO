//! Codex supplies a thread-wide cumulative counter and a last-request context reading.
//! A resumed thread may omit its baseline. In that case only the first last-request
//! reading can safely be charged, then successive cumulative differences are exact.
use super::super::compaction::{Progress, TokenBreakdown};
use serde_json::Value;

#[derive(Default)]
pub(super) struct Meter {
    previous: TokenBreakdown,
    main: TokenBreakdown,
    compact: TokenBreakdown,
    manual: bool,
    resumed: bool,
}

impl Meter {
    pub(super) fn open(&mut self, resumed: bool, manual: bool, baseline: TokenBreakdown) {
        self.manual = manual;
        self.resumed = resumed;
        self.previous = baseline;
    }

    pub(super) fn record(&mut self, progress: &mut Progress, usage: &Value) {
        let last = &usage["last"];
        let context = TokenBreakdown::parse(last);
        let total = TokenBreakdown::parse(&usage["total"]);
        let compact = self.manual || progress.active;
        let cost = if compact {
            &mut self.compact
        } else {
            &mut self.main
        };
        let mut counter = |field: fn(&mut TokenBreakdown) -> &mut Option<u64>,
                           value: Option<u64>,
                           last: Option<u64>| {
            let old = field(&mut self.previous);
            let billed = field(cost);
            if let Some(value) = value {
                match *old {
                    Some(previous) if previous <= value => {
                        *billed = Some(billed.unwrap_or_default().saturating_add(value - previous));
                    }
                    Some(_) => return,
                    None if self.resumed => *billed = last.or(*billed),
                    None => *billed = Some(value),
                }
                *old = Some(value);
            } else if old.is_none() && last.is_some() {
                *billed = last;
            }
        };
        counter(
            |b| &mut b.input_tokens,
            total.input_tokens,
            context.input_tokens,
        );
        counter(
            |b| &mut b.output_tokens,
            total.output_tokens,
            context.output_tokens,
        );
        counter(
            |b| &mut b.cached_input_tokens,
            total.cached_input_tokens,
            context.cached_input_tokens,
        );
        counter(
            |b| &mut b.cache_creation_tokens,
            total.cache_creation_tokens,
            context.cache_creation_tokens,
        );
        counter(
            |b| &mut b.reasoning_output_tokens,
            total.reasoning_output_tokens,
            context.reasoning_output_tokens,
        );
        if compact {
            progress.ledger.compact = Some(self.compact);
        }
        progress.record_turn_usage(self.main);
        if last["totalTokens"]
            .as_u64()
            .is_some_and(|v| v > 0 && progress.used != Some(v))
        {
            progress.reset_breakdown();
        }
        progress.record_usage(
            last["totalTokens"].as_u64(),
            usage["modelContextWindow"].as_u64(),
            if compact {
                TokenBreakdown::default()
            } else {
                context
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn explicit_baseline_uses_differences_and_ignores_duplicate_replays() {
        let mut meter = Meter::default();
        meter.open(
            true,
            false,
            TokenBreakdown::parse(
                &json!({"inputTokens":4200,"outputTokens":275,"cachedInputTokens":3100}),
            ),
        );
        let mut p = Progress::default();
        let frame = json!({"last":{"totalTokens":95,"inputTokens":80,"outputTokens":15},"total":{"inputTokens":4450,"outputTokens":300,"cachedInputTokens":3140}});
        meter.record(&mut p, &frame);
        meter.record(&mut p, &frame);
        assert_eq!(p.used, Some(95));
        assert_eq!(p.usage(&Value::Null)["inputTokens"], 80);
        assert_eq!(p.turn_usage()["inputTokens"], 250);
        assert_eq!(p.turn_usage()["cachedInputTokens"], 40);
        assert_eq!(p.turn_usage()["outputTokens"], 25);
    }

    #[test]
    fn total_after_last_only_replaces_the_provisional_reading() {
        let mut meter = Meter::default();
        let mut p = Progress::default();
        meter.record(
            &mut p,
            &json!({"last":{"inputTokens":30,"outputTokens":1,"totalTokens":31}}),
        );
        meter.record(&mut p,&json!({"total":{"inputTokens":64,"outputTokens":12},"last":{"totalTokens":45,"inputTokens":34,"outputTokens":11}}));
        assert_eq!(p.turn_usage()["inputTokens"], 64);
        assert_eq!(p.turn_usage()["outputTokens"], 12);
        assert_eq!(p.used, Some(45));
    }

    #[test]
    fn inferred_resume_baseline_and_compaction_are_disjoint() {
        let mut meter = Meter::default();
        meter.open(true, false, TokenBreakdown::default());
        let mut p = Progress::default();
        meter.record(&mut p,&json!({"last":{"totalTokens":110,"inputTokens":100,"outputTokens":10},"total":{"inputTokens":1100,"outputTokens":210}}));
        p.active = true;
        meter.record(
            &mut p,
            &json!({"total":{"inputTokens":1900,"outputTokens":234}}),
        );
        p.finish("codex", &json!({}));
        meter.record(&mut p,&json!({"last":{"totalTokens":59,"inputTokens":51,"outputTokens":8},"total":{"inputTokens":1951,"outputTokens":242}}));
        assert_eq!(p.turn_usage()["inputTokens"], 151);
        assert_eq!(p.turn_usage()["outputTokens"], 18);
        assert_eq!(
            p.turn_usage()["compactionUsage"],
            json!({"inputTokens":800,"outputTokens":24})
        );
        assert_eq!(p.used, Some(59));
        assert!(p.turn_usage().get("otherUsage").is_none());
    }
}
