//! Metering during session admission, prompt updates and the bounded final drain.
use super::*;
use crate::provider_execution::compaction::{Progress, TokenBreakdown};
use crate::provider_registry::{model_context_window, positive_token_count};
use std::collections::HashMap;

const IDLE_GRACE: Duration = Duration::from_millis(300);
const MAX_OPEN_SESSIONS: usize = 64;

#[derive(Default)]
pub(super) struct Opening {
    sessions: HashMap<String, Progress>,
    bytes: usize,
    pub(super) rejection: Option<Value>,
}

impl Opening {
    pub(super) fn push(&mut self, id: &str, data: &Value, bytes: usize) -> Result {
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > LIMIT
            || (self.sessions.len() >= MAX_OPEN_SESSIONS && !self.sessions.contains_key(id))
        {
            return Err("ACP usage updates exceed admission budget".into());
        }
        let progress = self.sessions.entry(id.to_owned()).or_default();
        let (used, limit, tokens) = reading(data);
        progress.record_usage(used, limit, tokens);
        Ok(())
    }

    pub(super) fn take(&mut self, id: &str) -> Option<Progress> {
        std::mem::take(self).sessions.remove(id)
    }

    pub(super) fn admit(&mut self, id: &str, progress: &mut Progress) {
        if let Some(reading) = self.take(id) {
            // Session load can replay a prior turn's entire bill.
            progress.record_usage(reading.used, reading.limit, TokenBreakdown::default());
        }
    }

    pub(super) fn finish_kiro(&mut self, id: &str, progress: &mut Progress, reply: &Value) {
        progress.finish("kiro", reply);
        if let Some(reading) = self.take(id) {
            progress.record_usage(reading.used, reading.limit, reading.breakdown());
        }
        // A compact RPC's billable total is not a post-compaction context measurement.
        let data = &reply["usage"];
        progress.record_usage(
            progress
                .used
                .or_else(|| occupancy(reply))
                .or_else(|| occupancy(data)),
            window(reply).or_else(|| window(data)),
            TokenBreakdown::parse(data),
        );
        let cost = progress.breakdown();
        if cost != TokenBreakdown::default() {
            progress.ledger.add_compaction(cost);
            // Keep context details while excluding the compact RPC from main totals.
            progress.record_turn_usage(TokenBreakdown::default());
        }
    }
}

fn positive(data: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| positive_token_count(&data[*key]))
}

fn occupancy(data: &Value) -> Option<u64> {
    positive(
        data,
        &["used", "usedTokens", "used_tokens", "contextTokens"],
    )
    .or_else(|| positive_token_count(&data["contextUsage"]["usedTokens"]))
}

fn window(data: &Value) -> Option<u64> {
    positive(data, &["size", "maxTokens", "max_tokens", "windowTokens"])
        .or_else(|| model_context_window(data))
}

fn reading(frame: &Value) -> (Option<u64>, Option<u64>, TokenBreakdown) {
    let data = frame
        .get("usage")
        .filter(|v| v.is_object())
        .unwrap_or(frame);
    (
        occupancy(frame).or_else(|| occupancy(data)),
        window(frame).or_else(|| window(data)),
        TokenBreakdown::parse(data),
    )
}

fn record(progress: &mut Progress, frame: &Value, fallback: bool) -> bool {
    let (used, limit, tokens) = reading(frame);
    // Admission and compact RPCs must never infer occupancy from billable totals.
    let data = frame
        .get("usage")
        .filter(|v| v.is_object())
        .unwrap_or(frame);
    let used = used
        .or_else(|| positive(data, &["totalTokens", "total_tokens"]))
        .or_else(|| {
            tokens
                .input_tokens
                .zip(tokens.output_tokens)
                .map(|(input, output)| input.saturating_add(output))
                .filter(|total| (1..=crate::provider_registry::JS_MAX_SAFE_INTEGER).contains(total))
        });
    // Final RPC usage can be the billable cost of a turn rather than context occupancy.
    let context = used.filter(|_| !fallback || progress.used.is_none());
    let window = limit.filter(|_| !fallback || progress.limit.is_none());
    progress.record_usage(context, window, tokens);
    used.is_some()
}

fn prompt_usage(
    progress: &mut Progress,
    data: &Value,
    fallback: bool,
    pending: &mut TokenBreakdown,
) -> bool {
    // A compact operation can report cumulative snapshots and repeat the same
    // bill on completion. Only its accepted completion commits the merged cost.
    if !data["compactionId"].is_null() && (!progress.active || !progress.matches_id(data)) {
        return false;
    }
    if progress.active {
        let (used, limit, tokens) = reading(data);
        pending.merge(tokens);
        progress.record_usage(used, limit, TokenBreakdown::default());
        return false;
    }
    let measured = record(progress, data, fallback);
    let tokens = progress.breakdown();
    if tokens != TokenBreakdown::default() {
        progress.record_turn_usage(tokens);
    }
    measured
}

pub(super) async fn publish(state: &mut Turn<'_>) -> Result {
    state.publish_usage(false).await?;
    state.evaluate_budget(None)
}

pub(super) async fn update_opening(state: &mut Turn<'_>, data: &Value) -> Result {
    let (used, limit, _) = reading(data);
    state
        .compaction
        .record_usage(used, limit, TokenBreakdown::default());
    publish(state).await
}

impl stream::Stream {
    pub(super) fn record_update(&mut self, progress: &mut Progress, update: &Value) {
        // Cancellation may drop the publishing future after the reading was applied.
        self.measured |= prompt_usage(progress, update, false, &mut self.compaction_usage);
    }

    pub(super) fn record_reply(&mut self, progress: &mut Progress, result: &Value) -> bool {
        if !result["usage"].is_object() && model_context_window(result).is_none() {
            return false;
        }
        prompt_usage(progress, result, self.measured, &mut self.compaction_usage);
        true
    }

    fn finish_prompt(&mut self, progress: &mut Progress, frame: &Value, rpc: u32) -> bool {
        if frame["id"] != rpc || !frame["method"].is_null() {
            return false;
        }
        self.record_reply(progress, &frame["result"])
            || frame["result"]["stopReason"].is_string()
            || !frame["error"].is_null()
    }
}

pub(super) fn own_update<'a>(frame: &'a Value, id: &str) -> Option<&'a Value> {
    let params = &frame["params"];
    let update = &params["update"];
    (frame["method"] == "session/update"
        && frame["id"].is_null()
        && params["sessionId"] == id
        && acp::is_root_frame(frame)
        && !stream::is_replay(frame))
    .then_some(update)
}

impl Pipe {
    // Wait only at a terminal edge. A live provider is never polled for usage.
    pub(super) async fn finish_idle(
        &mut self,
        ctx: &mut Prompt<'_, '_>,
        rpc: u32,
        mut idle: Value,
    ) -> Result<Value> {
        let Some(id) = ctx.state.thread_id.clone() else {
            return Ok(idle);
        };
        let deadline = tokio::time::Instant::now() + IDLE_GRACE;
        while tokio::time::Instant::now() < deadline {
            let read = read_frame(&mut self.output, &mut self.partial_frame);
            let Ok(result) = tokio::time::timeout_at(deadline, read).await else {
                break;
            };
            let Some((mut frame, _)) = result? else { break };
            if let Some(update) = own_update(&frame, &id) {
                self.stream.handle(ctx, update).await?;
                if update["sessionUpdate"] == "state_update"
                    && update["state"] == "idle"
                    && update["stopReason"].is_string()
                {
                    idle = frame["params"]["update"].take();
                }
            } else if frame["id"] == rpc && frame["method"].is_null() {
                if !frame["error"].is_null() {
                    return Err(acp_session::failure(
                        ctx.state,
                        &frame["error"],
                        "ACP request rejected",
                    ));
                }
                // V2 may send an ACK or usage before the final prompt result.
                let result = frame.get_mut("result").ok_or("missing ACP result")?.take();
                if self.stream.record_reply(&mut ctx.state.compaction, &result) {
                    publish(ctx.state).await?;
                }
                if result["stopReason"].is_string() || !result["error"].is_null() {
                    return Ok(result);
                }
            }
        }
        Ok(idle)
    }

    async fn cancel_and_drain(mut self, id: &str, progress: &mut Progress) -> Result {
        self.send(acp::build_session_cancel_notification(id))
            .await?;
        if !self.prompt_sent {
            // No prompt was dispatched, so agents waiting for one need a real EOF.
            drop(self.input);
        }
        while let Some((frame, _)) = read_frame(&mut self.output, &mut self.partial_frame).await? {
            if !self.prompt_sent {
                // A cancelled admission or compact RPC is not a prompt usage sample.
                continue;
            }
            if let Some(update) = own_update(&frame, id) {
                if update["sessionUpdate"] == "usage_update" {
                    self.stream.record_update(progress, update);
                }
            } else if self
                .stream
                .finish_prompt(progress, &frame, acp_session::PROMPT_RPC)
            {
                break;
            }
        }
        Ok(())
    }

    pub(super) async fn cancel_acp(mut self, state: &mut Turn<'_>, driver: &str) {
        self.stream.finish_timing(state);
        let Some(id) = self.cancel_session.take() else {
            return;
        };
        // Terminal publication merges usage under the writer lock. A stop may have
        // already committed, so never publish a running snapshot from this path.
        match timeout(
            state.cancel_grace(),
            self.cancel_and_drain(&id, &mut state.compaction),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(_)) => tracing::debug!(driver, "ACP cancellation pipe closed"),
            Err(_) => tracing::warn!(driver, "ACP cancellation grace elapsed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmed_session_selects_its_own_opening_usage() -> Result {
        let mut pending = Opening::default();
        pending.push("s", &json!({"used":88,"size":1000}), 64)?;
        pending.push("other", &json!({"used":77}), 48)?;
        pending.push("s", &json!({"used":0,"size":2000}), 64)?;
        let reading = pending.take("s").ok_or("missing opening usage")?;
        assert_eq!((reading.used, reading.limit), (Some(88), Some(2000)));
        assert!(pending.take("other").is_none());
        assert!(pending.push("flood", &Value::Null, LIMIT + 1).is_err());
        Ok(())
    }

    #[test]
    fn resumed_history_only_updates_context_and_prompt_snapshots_replace_costs() -> Result {
        let mut pending = Opening::default();
        let mut progress = Progress::default();
        pending.push(
            "s",
            &json!({
                "contextWindowTokens":8192,
                "usage":{"usedTokens":1200,"inputTokens":990,"outputTokens":210,"cacheRead":800}
            }),
            128,
        )?;
        pending.admit("s", &mut progress);
        assert_eq!(
            progress.context_patch(),
            json!({"usedTokens":1200,"maxTokens":8192})
        );
        assert!(!progress.has_turn_usage());

        let mut stream = stream::Stream::default();
        for _ in 0..2 {
            stream.record_update(&mut progress, &json!({
                "used_tokens":1450,"context_window":16384,"usage":{"inputTokens":130,"outputTokens":10}
            }));
            assert!(stream.record_reply(&mut progress, &json!({
                "usage":{"totalTokens":150,"inputTokens":130,"outputTokens":20,"reasoningTokens":7}
            })));
        }
        assert_eq!((progress.used, progress.limit), (Some(1450), Some(16384)));
        assert_eq!(
            progress.turn_usage(),
            json!({
                "usageScope":"main_agent","usageStatus":"complete","hasSubagents":false,
                "inputTokens":130,"outputTokens":20,"reasoningTokens":7
            })
        );
        Ok(())
    }

    #[test]
    fn terminal_window_aliases_work_with_nested_costs_and_invalid_values() {
        for field in [
            "maxContextTokens",
            "modelContextWindow",
            "contextWindowTokens",
            "context_window",
        ] {
            let mut progress = Progress::default();
            let result = json!({(field):32000, "usage":{"totalTokens":36,"maxTokens":0}});
            assert!(stream::Stream::default().record_reply(&mut progress, &result));
            assert_eq!(
                progress.context_patch(),
                json!({"usedTokens":36,"maxTokens":32000})
            );
        }
        let frame = json!({"size":u64::MAX, "used":u64::MAX, "contextWindow":512});
        let (used, limit, _) = reading(&frame);
        assert_eq!((used, limit), (None, Some(512)));
    }

    #[test]
    fn kiro_compaction_preserves_session_measurements_and_merges_rpc_costs() -> Result {
        let mut pending = Opening::default();
        let mut progress = Progress::default();
        progress.record_usage(Some(900), Some(1000), TokenBreakdown::default());
        pending.push("other", &json!({"used":700,"outputTokens":40}), 32)?;
        pending.push(
            "s",
            &json!({"used":202,"size":2000,"inputTokens":160,"cachedInputTokens":60}),
            64,
        )?;
        pending.finish_kiro(
            "s",
            &mut progress,
            &json!({"summary":"ok","usage":{"totalTokens":980,"outputTokens":42,"reasoningOutputTokens":8}}),
        );
        assert!(progress.completed);
        assert_eq!(progress.before, Some(900));
        assert_eq!(progress.summary, "ok");
        let usage = progress.turn_usage();
        assert_eq!(usage["usageStatus"], "unavailable");
        assert!(usage.get("inputTokens").is_none());
        assert_eq!(
            usage["compactionUsage"],
            json!({
                "inputTokens":160,"cachedInputTokens":60,"outputTokens":42
            })
        );
        assert_eq!(
            progress.usage(&Value::Null),
            json!({"usedTokens":202,"maxTokens":2000,"inputTokens":160,
                "cachedInputTokens":60,"outputTokens":42,"reasoningOutputTokens":8})
        );
        assert!(pending.take("other").is_none());
        Ok(())
    }

    #[test]
    fn kiro_compaction_cost_alone_does_not_restore_context() {
        let mut progress = Progress::default();
        progress.record_usage(Some(900), Some(1000), TokenBreakdown::default());
        Opening::default().finish_kiro(
            "s",
            &mut progress,
            &json!({"usage":{"inputTokens":70,"outputTokens":8,"totalTokens":78}}),
        );
        assert_eq!(progress.before, Some(900));
        assert_eq!(progress.used, None);
        assert_eq!(progress.usage(&json!({"usedTokens":900})), Value::Null);
        assert_eq!(progress.breakdown().output_tokens, Some(8));
        assert_eq!(
            progress.turn_usage()["compactionUsage"],
            json!({"inputTokens":70,"outputTokens":8})
        );
    }

    #[test]
    fn prompt_cost_is_a_fallback_for_context_usage() {
        let mut progress = Progress::default();
        assert!(record(
            &mut progress,
            &json!({"inputTokens":40,"outputTokens":10,"contextWindow":150}),
            false
        ));
        assert_eq!((progress.used, progress.limit), (Some(50), Some(150)));
        record(
            &mut progress,
            &json!({"totalTokens":95,"maxTokens":180}),
            false,
        );
        assert_eq!((progress.used, progress.limit), (Some(95), Some(180)));
        record(
            &mut progress,
            &json!({"used":110,"size":200,"totalTokens":5}),
            false,
        );
        record(
            &mut progress,
            &json!({"used":20,"maxTokens":30,"cachedInputTokens":15}),
            true,
        );
        assert_eq!((progress.used, progress.limit), (Some(110), Some(200)));
        assert_eq!(progress.usage(&Value::Null)["cachedInputTokens"], 15);
        record(
            &mut progress,
            &json!({"used":41,"size":4096,"usage":{"totalTokens":900,"outputTokens":7}}),
            false,
        );
        assert_eq!((progress.used, progress.limit), (Some(41), Some(4096)));
        assert_eq!(progress.usage(&Value::Null)["outputTokens"], 7);
    }

    #[test]
    fn idle_usage_does_not_fence_the_matching_final_rpc_breakdown() {
        let rpc = acp_session::PROMPT_RPC;
        let mut stream = stream::Stream::default();
        let mut progress = Progress::default();
        let usage = json!({"method":"session/update","params":{"sessionId":"s",
            "update":{"sessionUpdate":"usage_update","used":5000,"size":64000}}});
        stream.record_update(&mut progress, &usage["params"]["update"]);
        assert!(!stream.finish_prompt(&mut progress, &usage, rpc));
        let reply =
            json!({"id":rpc,"result":{"usage":{"totalTokens":5,"inputTokens":3,"outputTokens":2}}});
        assert!(!stream.finish_prompt(&mut progress, &reply, rpc + 1));
        assert!(progress.usage(&Value::Null)["inputTokens"].is_null());
        assert!(stream.finish_prompt(&mut progress, &reply, rpc));
        assert_eq!(
            progress.usage(&Value::Null),
            json!({"usedTokens":5000,"maxTokens":64000,
            "inputTokens":3,"outputTokens":2})
        );
    }

    #[test]
    fn cancelled_cost_does_not_replace_pre_cancel_occupancy() {
        let mut stream = stream::Stream::default();
        let mut progress = Progress::default();
        stream.record_update(&mut progress, &json!({"used":5000,"size":64000}));
        let rpc = acp_session::PROMPT_RPC;
        let stopped =
            json!({"id":rpc,"result":{"stopReason":"cancelled","usage":{"totalTokens":5}}});
        assert!(stream.finish_prompt(&mut progress, &stopped, rpc));
        assert_eq!((progress.used, progress.limit), (Some(5000), Some(64000)));
    }

    #[test]
    fn terminal_usage_does_not_cross_sessions_or_subagents() {
        let mut frame = json!({"method":"session/update","params":{"sessionId":"s",
            "update":{"sessionUpdate":"usage_update","used":50}}});
        assert!(own_update(&frame, "s").is_some());
        assert!(own_update(&frame, "other").is_none());
        frame["params"]["update"]["_meta"] =
            json!({"cognition.ai/subagent_context":{"parentAgentId":"parent"}});
        assert!(own_update(&frame, "s").is_none());
    }
}
