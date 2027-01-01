//! Normalize confirmed provider compactions and their post-compaction context readings.
//! Never count an acknowledgement or reuse the last pre-compaction usage.
use super::{Job, exec_error::ExecResult};
use serde_json::{Value, json};
mod ledger;
mod usage;
pub(crate) use usage::TokenBreakdown;

impl Job {
    pub(super) fn compact(&self) -> bool {
        self.text.trim().eq_ignore_ascii_case("/compact") && self.images.is_empty()
    }
    pub(super) fn requested_compaction(&self) -> bool {
        self.images.is_empty()
            && self
                .text
                .split_whitespace()
                .next()
                .is_some_and(|cmd| cmd.eq_ignore_ascii_case("/compact"))
    }
}

pub(super) async fn bounded(job: &Job, execute: impl Future<Output = ExecResult>) -> ExecResult {
    job.watchdog
        .run(job.requested_compaction(), Box::pin(execute))
        .await
}

#[derive(Default)]
pub(super) struct Progress {
    pub active: bool,
    pub index: usize,
    pub position: Option<i64>,
    seen: std::collections::HashSet<String>,
    current_id: Option<String>,
    pub completed: bool,
    pub used: Option<u64>,
    pub estimate: Option<u64>,
    pub ledger: ledger::Ledger,
    pub limit: Option<u64>,
    breakdown: TokenBreakdown,
    published: Option<(std::time::Instant, usage::Reading)>,
    pub before: Option<u64>,
    pub summary: String,
    pub driver: Option<&'static str>,
}

impl Progress {
    pub(crate) fn reset_breakdown(&mut self) {
        self.breakdown = TokenBreakdown::default();
    }
    pub(super) fn breakdown(&self) -> TokenBreakdown {
        self.breakdown
    }

    pub fn matches_id(&self, data: &Value) -> bool {
        self.current_id
            .as_deref()
            .zip(data["compactionId"].as_str())
            .is_some_and(|(a, b)| a == b)
    }

    pub fn begin(&mut self, driver: &'static str, data: &Value) -> ExecResult<bool> {
        let key = data["compactionId"]
            .as_str()
            .or_else(|| data["itemId"].as_str())
            .or_else(|| data["id"].as_str());
        if self.active && (self.current_id.is_some() || key.is_none()) {
            return Ok(self
                .current_id
                .as_deref()
                .zip(key)
                .is_none_or(|(a, b)| a == b));
        }
        if let Some(id) = key {
            if self.seen.contains(id) {
                return Ok(false);
            }
            if id.len() > 1024 || self.seen.len() >= 1024 {
                return Err("Too many compaction identifiers".into());
            }
            self.seen.insert(id.to_owned());
        }
        self.current_id = key.map(str::to_owned);
        if self.active {
            return Ok(true);
        }
        if self.completed {
            self.index += 1;
            self.position = None;
            self.summary.clear();
            self.before = None;
            self.completed = false;
        }
        self.driver = Some(driver);
        self.active = true;
        self.before = before_count(data).or(self.used);
        Ok(true)
    }
    pub fn confirm(&self, job: &Job) -> ExecResult {
        if self.active || (job.requested_compaction() && !self.completed) {
            return Err("Provider did not confirm context compaction".into());
        }
        Ok(())
    }
    pub fn finish(&mut self, driver: &'static str, data: &Value) {
        self.driver = Some(driver);
        self.active = false;
        self.completed = true;
        self.breakdown = TokenBreakdown::default();
        self.estimate = data["estimatedTokensAfter"].as_u64();
        if driver == "pi" {
            let usage = &data["usage"];
            if let (Some(input), Some(output)) = (usage["input"].as_u64(), usage["output"].as_u64())
            {
                self.ledger.add_compaction(TokenBreakdown {
                    input_tokens: Some(
                        input
                            .saturating_add(usage["cacheRead"].as_u64().unwrap_or(0))
                            .saturating_add(usage["cacheWrite"].as_u64().unwrap_or(0)),
                    ),
                    output_tokens: Some(output),
                    cached_input_tokens: usage["cacheRead"].as_u64(),
                    cache_creation_tokens: usage["cacheWrite"].as_u64(),
                    reasoning_output_tokens: None,
                });
            }
        }
        let count = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| data[*k].as_u64().or_else(|| data["_meta"][*k].as_u64()))
        };
        self.before = before_count(data).or(self.before).or(self.used);
        self.published = None;
        self.used = count(&[
            "afterTokenCount",
            "tokensAfter",
            "postTokens",
            "post_tokens",
        ]);
        self.update_summary(data);
    }
    pub fn update_summary(&mut self, data: &Value) {
        if let Some(text) = data["summary"]
            .as_str()
            .or_else(|| data["text"].as_str())
            .filter(|s| !s.trim().is_empty())
        {
            self.summary = text.to_owned();
        } else if let Some(chunks) = data["summary"].as_array().filter(|v| !v.is_empty()) {
            let text = chunks
                .iter()
                .filter_map(|v| v["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if !text.trim().is_empty() {
                self.summary = text;
            }
        }
    }
    pub fn item(
        &self,
        job: &Job,
        nonce: &str,
        turn: Option<String>,
        started: Option<&str>,
        now: &str,
        ordinal: i64,
    ) -> Value {
        let id = if self.index == 0 {
            format!("compaction:{nonce}")
        } else {
            format!("compaction:{nonce}:{}", self.index)
        };
        let mut item = json!({"id":id,"type":"compaction","driver":self.driver,
           "threadId":job.thread,"runId":job.run["id"],"nodeId":job.node["id"],"providerThreadId":job.run["providerThreadId"],
           "providerTurnId":turn,"nativeItemRef":null,"parentItemId":null,"ordinal":ordinal,"status":"completed",
           "title":null,"trigger":if job.requested_compaction() && !job.idle_compaction{"manual"}else{"auto"},"startedAt":started,"completedAt":now,"updatedAt":now});
        if let Some(n) = self.before {
            item["beforeTokenCount"] = json!(n);
        }
        if self.completed
            && let Some(n) = self.used
        {
            item["afterTokenCount"] = json!(n);
        }
        if !self.summary.is_empty() {
            item["summary"] = json!(self.summary);
        }
        item
    }
}

fn before_count(data: &Value) -> Option<u64> {
    [
        "beforeTokenCount",
        "tokensBefore",
        "preTokens",
        "pre_tokens",
    ]
    .iter()
    .find_map(|k| data[*k].as_u64().or_else(|| data["_meta"][*k].as_u64()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_estimate_and_summary_cost_are_separate_from_context_measurements() {
        let mut progress = Progress::default();
        let data = json!({"tokensBefore":12000,"estimatedTokensAfter":900,"summary":"short",
            "usage":{"input":8000,"cacheRead":3000,"cacheWrite":400,"output":500}});
        progress.finish("pi", &data);
        assert_eq!(progress.before, Some(12000));
        assert_eq!(progress.used, None);
        assert_eq!(
            progress.usage(&Value::Null),
            json!({"usedTokens":900,"estimated":true})
        );
        assert_eq!(
            progress.turn_usage()["compactionUsage"],
            json!({"inputTokens":11400,"outputTokens":500,"cachedInputTokens":3000,"cacheCreationTokens":400})
        );
        assert!(progress.turn_usage().get("otherUsage").is_none());
    }
}
