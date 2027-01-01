//! Price settled turns during the same indexed traversal that computes token totals.
use crate::usage_rpc::pricing::{self, Rates};
use coop_server_runtime::provider_registry::valid_output_sample;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Default, Clone, Copy)]
struct Tokens {
    input: u64,
    cached: u64,
    created: u64,
    output: u64,
}

fn counter(primary: &Value, fallback: &Value, key: &str) -> Option<u64> {
    primary[key].as_u64().or_else(|| fallback[key].as_u64())
}

// A malformed main-thread field must not borrow a different meter's numerator or time.
fn meter_field(usage: &Value, fallback: &Value, key: &str) -> Option<u64> {
    usage
        .get(key)
        .filter(|v| !v.is_null())
        .unwrap_or(&fallback[key])
        .as_u64()
}

fn output_sample(usage: &Value, fallback: &Value) -> Option<(u64, u64)> {
    let tokens = meter_field(usage, fallback, "outputTokens")?;
    let ms = meter_field(usage, fallback, "outputDurationMs")?;
    valid_output_sample(tokens, ms).then_some((tokens, ms))
}

impl Tokens {
    fn read(usage: &Value, fallback: &Value) -> Self {
        let get = |key| counter(usage, fallback, key).unwrap_or_default();
        Self {
            input: get("inputTokens"),
            cached: get("cachedInputTokens"),
            created: get("cacheCreationTokens"),
            output: get("outputTokens"),
        }
    }

    fn add(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.cached = self.cached.saturating_add(other.cached);
        self.created = self.created.saturating_add(other.created);
        self.output = self.output.saturating_add(other.output);
    }

    fn estimate(self, rates: Rates) -> Option<Estimate> {
        let uncached = self
            .input
            .saturating_sub(self.cached)
            .saturating_sub(self.created);
        let [input, read, write, output, savings] =
            rates.costs(uncached, self.cached, self.created, self.output);
        Estimate::new(input + read + write + output, savings)
    }
}

#[derive(Clone, Copy, Default)]
struct Estimate {
    cost: f64,
    savings: f64,
}

impl Estimate {
    fn new(cost: f64, savings: f64) -> Option<Self> {
        (cost.is_finite() && savings.is_finite()).then_some(Self { cost, savings })
    }

    fn plus(self, other: Self) -> Option<Self> {
        Self::new(self.cost + other.cost, self.savings + other.savings)
    }

    fn write(self, target: &mut Value) {
        target["estimatedCostUsd"] = json!(self.cost);
        target["cacheSavingsUsd"] = json!(self.savings);
    }
}

fn model<'a>(turn: &'a Value, requested: Option<&'a str>) -> Option<&'a str> {
    // Aggregate counters cannot be split between multiple reported models.
    if let Some(models) = turn["turnTokenUsage"]["models"].as_array()
        && let Some(first) = models.first()
    {
        return models
            .iter()
            .all(|entry| entry == first)
            .then_some(first.as_str()?);
    }
    turn["model"].as_str().or(requested)
}

#[derive(Default)]
struct Totals {
    turns: u64,
    own: Tokens,
    children: Tokens,
    compaction: Option<Tokens>,
    duration: u64,
    timed: u64,
    ttft_sum_ms: u64,
    ttft_count: u64,
    estimate: Estimate,
    priced: bool,
    incomplete: bool,
}

impl Totals {
    fn record(
        &mut self,
        turn: &Value,
        child: bool,
        native: bool,
        rate: Option<Rates>,
    ) -> Option<Estimate> {
        let usage = &turn["turnTokenUsage"];
        // A context snapshot may describe compaction or a whole subagent tree.
        // An unavailable main ledger cannot be reconstructed from that snapshot.
        let scoped_elsewhere = usage["usageStatus"] == "unavailable"
            && (usage["compactionUsage"].is_object()
                || usage["otherUsage"].is_object()
                || usage["hasSubagents"] == true);
        let fallback = if scoped_elsewhere {
            &Value::Null
        } else {
            &turn["tokenUsage"]
        };
        if usage["localCommand"] == true {
            return None;
        }

        let own = Tokens::read(usage, fallback);
        if child {
            self.children.add(own);
        } else {
            self.turns += 1;
            self.own.add(own);
            if let Some(ms) =
                meter_field(usage, fallback, "ttftMs").filter(|&ms| ms < (1_u64 << 53))
            {
                self.ttft_sum_ms = self.ttft_sum_ms.saturating_add(ms);
                self.ttft_count += 1;
            }
            if let Some((tokens, ms)) = output_sample(usage, fallback) {
                self.duration = self.duration.saturating_add(ms);
                self.timed = self.timed.saturating_add(tokens);
            }
        }

        // Legacy providers recorded compaction as otherUsage with hasSubagents=false.
        let other = &usage["otherUsage"];
        let compact = if usage["compactionUsage"].is_object() {
            &usage["compactionUsage"]
        } else if usage["hasSubagents"] == false {
            other
        } else {
            &Value::Null
        };
        let extra = Tokens::read(compact, &Value::Null);
        if compact.is_object() {
            self.compaction.get_or_insert_default().add(extra);
        }
        if native && usage["hasSubagents"] == true && (!child || usage["usageStatus"] == "complete")
        {
            let sub = Tokens::read(other, &Value::Null);
            self.children.add(sub);
            // Native otherUsage carries no child model or rate.
            self.incomplete |= sub.input > 0 || sub.output > 0;
        }
        let complete = (counter(usage, fallback, "inputTokens").is_some()
            && counter(usage, fallback, "outputTokens").is_some())
            || (scoped_elsewhere
                && usage["hasSubagents"] != true
                && compact["inputTokens"].is_u64()
                && compact["outputTokens"].is_u64());
        let estimate = rate
            .filter(|_| complete)
            .and_then(|r| own.estimate(r)?.plus(extra.estimate(r)?));
        if let Some(value) = estimate.and_then(|amount| self.estimate.plus(amount)) {
            self.estimate = value;
            self.priced = true;
        } else {
            self.incomplete = true;
        }
        estimate
    }

    fn finish(self, mut result: Value) -> Value {
        result["turnCount"] = json!(self.turns);
        result["totalInputTokens"] = json!(self.own.input);
        result["totalCachedInputTokens"] = json!(self.own.cached);
        result["totalCacheCreationTokens"] = json!(self.own.created);
        result["ttftSumMs"] = json!(self.ttft_sum_ms);
        result["ttftCount"] = json!(self.ttft_count);
        result["totalOutputTokens"] = json!(self.own.output);
        result["totalOutputDurationMs"] = json!(self.duration);
        result["timedOutputTokens"] = json!(self.timed);
        result["subagentInputTokens"] = json!(self.children.input);
        result["subagentCachedInputTokens"] = json!(self.children.cached);
        result["subagentCacheCreationTokens"] = json!(self.children.created);
        result["subagentOutputTokens"] = json!(self.children.output);
        if let Some(tokens) = self.compaction {
            result["compactionUsage"] =
                json!({"inputTokens":tokens.input,"outputTokens":tokens.output});
            if tokens.cached > 0 {
                result["compactionUsage"]["cachedInputTokens"] = json!(tokens.cached);
            }
            if tokens.created > 0 {
                result["compactionUsage"]["cacheCreationTokens"] = json!(tokens.created);
            }
        }
        if self.priced && self.incomplete {
            self.estimate.write(&mut result["partialCost"]);
        } else if self.priced {
            self.estimate.write(&mut result);
        }
        if result["latestCompaction"].is_null()
            && let Some(fields) = result.as_object_mut()
        {
            fields.remove("latestCompaction");
        }
        result
    }
}

pub(super) fn telemetry(
    conn: &Connection,
    id: &str,
    projected: &mut Value,
) -> rusqlite::Result<Value> {
    let mut window = HashMap::new();
    for turn in projected.as_array_mut().into_iter().flatten() {
        if let Some(fields) = turn.as_object_mut() {
            fields.remove("usageEstimate");
        }
        if let Some(key) = turn["id"].as_str() {
            window.insert(key.to_owned(), turn);
        }
    }
    let rates = pricing::for_database(conn);
    let mut stmt = conn.prepare_cached(include_str!("thread_telemetry.sql"))?;
    let mut rows = stmt.query([id])?;
    let mut totals = Totals::default();
    let mut metadata = None;
    while let Some(row) = rows.next()? {
        let Some(turn_id) = row.get_ref("turn_id")?.as_str_or_null()? else {
            let raw = row.get_ref("payload")?.as_bytes()?;
            metadata = Some(serde_json::from_slice(raw).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    4,
                    rusqlite::types::Type::Text,
                    Box::new(err),
                )
            })?);
            continue;
        };
        let child = row.get("child")?;
        let native = row.get("native")?;
        let requested = row.get_ref("requested")?.as_str_or_null()?;
        let rate = |turn: &Value| model(turn, requested).and_then(|m| rates.get(m).copied());
        if let Some(turn) = window.get_mut(turn_id) {
            if let Some(value) = totals.record(turn, child, native, rate(turn)) {
                value.write(&mut turn["usageEstimate"]);
            }
        } else {
            let turn =
                serde_json::from_slice(row.get_ref("payload")?.as_bytes()?).unwrap_or(Value::Null);
            totals.record(&turn, child, native, rate(&turn));
        }
    }
    Ok(totals.finish(metadata.ok_or(rusqlite::Error::QueryReturnedNoRows)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_is_filtered_before_summing_without_discarding_billable_output() {
        let mut totals = Totals::default();
        for (output, ms, child) in [
            (3, 250, false),
            (1_600, 1_000, false),
            (500, 1_000, false),
            (2, 1_000, false),
            (10, 249, false),
            (499, 1_000, false),
            (50, 1_000, true),
        ] {
            let turn = json!({"turnTokenUsage":{"outputTokens":output,"outputDurationMs":ms}});
            totals.record(&turn, child, false, None);
        }
        let result = totals.finish(json!({}));
        assert_eq!(result["totalOutputTokens"], 2_614);
        assert_eq!(result["timedOutputTokens"], 502);
        assert_eq!(result["totalOutputDurationMs"], 1_250);
        assert_eq!(result["subagentOutputTokens"], 50);
    }

    #[test]
    fn standalone_compaction_does_not_count_the_context_as_main_output() {
        let compact = json!({"inputTokens":160,"cachedInputTokens":60,"outputTokens":42});
        let turn = json!({
            "turnTokenUsage":{"usageStatus":"unavailable","compactionUsage":compact},
            "tokenUsage":{"usedTokens":202,"inputTokens":160,"cachedInputTokens":60,
                "outputTokens":42,"outputDurationMs":1000}
        });
        let mut totals = Totals::default();
        totals.record(&turn, false, false, None);
        let result = totals.finish(json!({}));
        assert_eq!(result["totalInputTokens"], 0);
        assert_eq!(result["totalOutputTokens"], 0);
        assert_eq!(result["timedOutputTokens"], 0);
        assert_eq!(result["totalOutputDurationMs"], 0);
        assert_eq!(result["compactionUsage"], compact);
    }

    #[test]
    fn invalid_samples_cannot_fall_back_to_a_valid_legacy_meter() {
        let legacy = json!({"outputTokens":10,"outputDurationMs":500});
        assert_eq!(output_sample(&Value::Null, &legacy), Some((10, 500)));
        for invalid in [
            json!({"outputDurationMs":-1}),
            json!({"outputDurationMs":9_007_199_254_740_992_u64}),
            json!({"outputTokens":3.5}),
            json!({"outputTokens":"10"}),
        ] {
            assert_eq!(output_sample(&invalid, &legacy), None);
        }
    }

    #[test]
    fn overlapping_caches_still_have_a_price() {
        let mut totals = Totals::default();
        let turn = json!({"turnTokenUsage":{
            "inputTokens":10, "cachedInputTokens":8, "cacheCreationTokens":5, "outputTokens":2,
            "compactionUsage":{"inputTokens":4,"cachedInputTokens":6,"outputTokens":1}
        }});
        let price = totals.record(&turn, false, true, Some(Rates::default()));
        assert!(price.is_some());
        let result = totals.finish(json!({}));
        assert_eq!(result["estimatedCostUsd"], 0.0);
        assert_eq!(result["totalCacheCreationTokens"], 5);
    }

    #[test]
    fn paged_totals_and_latest_compaction_include_unloaded_turns() -> rusqlite::Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../../coop-sqlite/src/migrations/tables.sql"))?;
        db.execute_batch(include_str!("../../coop-sqlite/src/migrations/indexes.sql"))?;
        db.execute_batch(
            r#"
            INSERT INTO orchestration_v2_projection_threads
              (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
            VALUES ('main','p','Main','work','default','default','1','2','{}');
            INSERT INTO orchestration_v2_projection_runs
              (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES ('undo','main',1,'work','rolled_back','1','{}');
            INSERT INTO orchestration_v2_projection_provider_turns
              (provider_turn_id,thread_id,provider_thread_id,node_id,ordinal,status,payload_json)
            VALUES ('old','main','pt','n',1,'completed',
              '{"id":"old","turnTokenUsage":{"ttftMs":0,"cacheCreationTokens":5,"hasSubagents":true,
                "otherUsage":{"inputTokens":13,"cachedInputTokens":6,"cacheCreationTokens":3,"outputTokens":2}}}'),
              ('new','main','pt','n',2,'completed',
              '{"id":"new","tokenUsage":{"ttftMs":44,"cacheCreationTokens":7}}'),
              ('local','main','pt','n',3,'completed',
              '{"id":"local","turnTokenUsage":{"localCommand":true,"ttftMs":123,"cacheCreationTokens":30,
                "hasSubagents":true,"otherUsage":{"inputTokens":90,"cachedInputTokens":90}}}'),
              ('gone','main','pt','n',4,'rolled_back','{"id":"gone","tokenUsage":{"ttftMs":60}}');
            INSERT INTO orchestration_v2_projection_turn_items
              (turn_item_id,thread_id,run_id,provider_turn_id,ordinal,type,status,updated_at,payload_json)
            VALUES ('late-edit','main',NULL,'old',9,'compaction','completed','9','{"completedAt":"1"}'),
              ('z','main',NULL,'old',2,'compaction','completed','4','{"completedAt":"4"}'),
              ('a','main',NULL,'old',2,'compaction','completed','4','{}'),
              ('zz','main',NULL,'old',1,'compaction','completed','4','{}'),
              ('turn','main',NULL,'gone',10,'compaction','completed','5','{}'),
              ('run','main','undo',NULL,11,'compaction','completed','6','{}'),
              ('item','main',NULL,NULL,12,'compaction','rolled_back','7','{}'),
              ('cmd','main',NULL,'local',13,'command_execution','completed','8','{}');
            "#,
        )?;
        let mut page = json!([{"id":"new","tokenUsage":{"ttftMs":44,"cacheCreationTokens":7}}]);
        let result = telemetry(&db, "main", &mut page)?;
        assert_eq!(result, telemetry(&db, "main", &mut json!([]))?);
        assert_eq!(result["latestCompaction"]["itemId"], "z");
        assert_eq!(result["compactionCount"], 4);
        assert_eq!(result["stepCount"], 4);
        assert_eq!(result["turnCount"], 2);
        assert_eq!(result["ttftCount"], 2);
        assert_eq!(result["ttftSumMs"], 44);
        assert_eq!(result["totalCacheCreationTokens"], 12);
        assert_eq!(result["subagentInputTokens"], 13);
        assert_eq!(result["subagentCachedInputTokens"], 6);
        assert_eq!(result["subagentCacheCreationTokens"], 3);
        Ok(())
    }
}
