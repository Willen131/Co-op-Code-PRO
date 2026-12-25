//! @layer L3
//! @purpose Normalize confirmed provider compactions and their post-compaction context readings.
//! @invariants Never count an acknowledgement or reuse the last pre-compaction usage.
//! @public-surface Progress
use super::Job;
use serde_json::{Value, json};
use std::time::Duration;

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

pub(super) async fn bounded(
    job: &Job,
    execute: impl Future<Output = Result<(), &'static str>>,
) -> Result<(), &'static str> {
    let mut deadline = job.compaction_deadline.subscribe();
    let turn_limit = tokio::time::Instant::now() + Duration::from_secs(3600);
    let manual = job
        .requested_compaction()
        .then(|| tokio::time::Instant::now() + Duration::from_secs(300));
    tokio::pin!(execute);
    loop {
        let compact = manual.or(*deadline.borrow_and_update());
        let end = compact.unwrap_or(turn_limit).min(turn_limit);
        tokio::select! {
            result=&mut execute=>return result,
            _=deadline.changed()=>continue,
            _=tokio::time::sleep_until(end)=>return Err(if end==turn_limit {"Provider turn timed out"} else {"Context compaction timed out after 5 minutes"}),
        }
    }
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
    pub other_usage: Option<Value>,
    pub limit: Option<u64>,
    pub before: Option<u64>,
    pub summary: String,
    pub driver: Option<&'static str>,
}

impl Progress {
    pub fn matches_id(&self, data: &Value) -> bool {
        self.current_id
            .as_deref()
            .zip(data["compactionId"].as_str())
            .is_some_and(|(a, b)| a == b)
    }

    pub fn begin(&mut self, driver: &'static str, data: &Value) -> Result<bool, &'static str> {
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
                return Err("Too many compaction identifiers");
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
    pub fn confirm(&self, job: &Job) -> Result<(), &'static str> {
        if self.active || (job.requested_compaction() && !self.completed) {
            return Err("Provider did not confirm context compaction");
        }
        Ok(())
    }
    pub fn finish(&mut self, driver: &'static str, data: &Value) {
        self.driver = Some(driver);
        self.active = false;
        self.completed = true;
        self.estimate = data["estimatedTokensAfter"].as_u64();
        if driver == "pi" {
            let usage = &data["usage"];
            if let (Some(input), Some(output)) = (usage["input"].as_u64(), usage["output"].as_u64())
            {
                self.add_usage(
                    input
                        .saturating_add(usage["cacheRead"].as_u64().unwrap_or(0))
                        .saturating_add(usage["cacheWrite"].as_u64().unwrap_or(0)),
                    output,
                );
            }
        }
        let count = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| data[*k].as_u64().or_else(|| data["_meta"][*k].as_u64()))
        };
        self.before = before_count(data).or(self.before).or(self.used);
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
    pub fn add_usage(&mut self, input: u64, output: u64) {
        let usage = self.other_usage.get_or_insert_with(|| json!({}));
        for (key, amount) in [("inputTokens", input), ("outputTokens", output)] {
            usage[key] = json!(usage[key].as_u64().unwrap_or(0).saturating_add(amount));
        }
    }

    pub fn usage(&self, old: &Value) -> Value {
        let Some(used) = self.used.or(self.estimate) else {
            return Value::Null;
        };
        let mut usage = json!({"usedTokens":used});
        if self.used.is_none() {
            usage["estimated"] = json!(true);
        }
        if let Some(limit) = self
            .limit
            .filter(|v| *v > 0)
            .or_else(|| old["maxTokens"].as_u64().filter(|v| *v > 0))
        {
            usage["maxTokens"] = json!(limit);
        }
        for key in [
            "autoCompactThreshold",
            "autoCompactThresholdSource",
            "compactsAutomatically",
        ] {
            if let Some(value) = old.get(key) {
                usage[key] = value.clone();
            }
        }
        usage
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
            progress.other_usage,
            Some(json!({"inputTokens":11400,"outputTokens":500}))
        );
    }
}
