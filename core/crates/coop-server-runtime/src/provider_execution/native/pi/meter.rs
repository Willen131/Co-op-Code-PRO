//! Pi replays per-message snapshots in partial and final frames.
use super::*;
use crate::provider_registry::{model_context_window, positive_token_count};

#[derive(Default)]
pub(in crate::provider_execution::native) struct Meter {
    previous: TokenBreakdown,
    current: TokenBreakdown,
}

#[derive(Clone, Copy)]
pub(super) enum Reading {
    Opening,
    Message,
    Settled,
}

pub(super) fn context_window(data: &Value) -> Option<u64> {
    [&data["model"], data, &data["contextUsage"], &data["usage"]]
        .into_iter()
        .find_map(model_context_window)
}

fn normalized(data: &Value, mut tokens: TokenBreakdown) -> (Option<u64>, TokenBreakdown) {
    if tokens
        .input_tokens
        .or(tokens.cached_input_tokens)
        .or(tokens.cache_creation_tokens)
        .is_some()
    {
        tokens.input_tokens = Some(
            tokens
                .input_tokens
                .unwrap_or_default()
                .saturating_add(tokens.cached_input_tokens.unwrap_or_default())
                .saturating_add(tokens.cache_creation_tokens.unwrap_or_default()),
        );
    }
    let used = ["totalTokens", "total_tokens"]
        .into_iter()
        .find_map(|key| positive_token_count(&data[key]))
        .or_else(|| {
            Some(
                tokens
                    .input_tokens?
                    .saturating_add(tokens.output_tokens.unwrap_or_default()),
            )
        });
    (used, tokens)
}

pub(super) fn usage(data: &Value) -> (Option<u64>, TokenBreakdown) {
    normalized(data, TokenBreakdown::parse(data))
}

impl Meter {
    pub(super) fn begin(&mut self, progress: &mut Progress) {
        self.previous = progress.ledger.main.unwrap_or_default();
        self.current = TokenBreakdown::default();
        progress.reset_breakdown();
    }

    pub(super) fn capture(
        &mut self,
        progress: &mut Progress,
        data: &Value,
        reading: Reading,
    ) -> bool {
        let raw = &data["usage"];
        let (total, tokens) = match reading {
            Reading::Message => {
                // Merge before adding the cache so sparse corrections never add it twice.
                self.current.merge(TokenBreakdown::parse(raw));
                normalized(raw, self.current)
            }
            Reading::Opening | Reading::Settled => usage(raw),
        };
        let explicit = ["tokens", "usedTokens", "used_tokens"]
            .into_iter()
            .find_map(|key| positive_token_count(&data["contextUsage"][key]));
        let limit = context_window(data);
        let (used, tokens) = match reading {
            // Session state describes the previous turn. Terminal summaries may repeat
            // the whole bill, which cannot replace the latest message's context.
            Reading::Opening => (explicit.or(total), TokenBreakdown::default()),
            Reading::Settled if progress.ledger.main.is_some() => {
                (explicit, TokenBreakdown::default())
            }
            _ => (explicit.or(total), tokens),
        };
        if used.is_none() && limit.is_none() && tokens == TokenBreakdown::default() {
            return false;
        }
        progress.record_usage(used, limit, tokens);
        if tokens != TokenBreakdown::default() {
            progress.record_turn_usage(self.previous.plus(tokens));
        }
        true
    }

    pub(super) async fn publish(
        &mut self,
        state: &mut Turn<'_>,
        data: &Value,
        reading: Reading,
    ) -> Result {
        if self.capture(&mut state.compaction, data, reading) {
            state.publish_usage(false).await?;
            state.evaluate_budget(None)?;
        }
        Ok(())
    }
}
