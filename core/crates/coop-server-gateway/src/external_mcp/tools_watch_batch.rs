//! Multi-thread zero-polling watch aggregation, SQLite plan/subagent enrichment, and plan-preserving budget fitting.
//! Zero polling via broadcast::Receiver fan-in + timeout_at

use std::collections::HashSet;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::*;

const MAX_WATCH_THREADS: usize = 8;
const MAX_SUBTITLE_CHARS: usize = 96;
const MAX_STEP_TEXT_BYTES: usize = 256;
const WATCH_PROMPT_EXTRA_KEYS: [&str; 7] = [
    "questions",
    "options",
    "detail",
    "summary",
    "command",
    "prompt",
    "title",
];

enum WakeSignal {
    Event {
        idx: usize,
        seq: u64,
        deleted: bool,
        finished: bool,
    },
    Lagged,
    Closed,
}

struct AbortGuard(Vec<JoinHandle<()>>);
impl Drop for AbortGuard {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

fn parse_thread_ids(args: &Value) -> Result<Vec<String>, McpError> {
    let raw = args
        .get("threadIds")
        .and_then(Value::as_array)
        .filter(|arr| (1..=MAX_WATCH_THREADS).contains(&arr.len()))
        .ok_or_else(|| error("`threadIds` must contain 1 to 8 thread IDs"))?;
    let (mut seen, mut out) = (
        HashSet::with_capacity(raw.len()),
        Vec::with_capacity(raw.len()),
    );
    for item in raw {
        let tid = item
            .as_str()
            .filter(|s| valid_id_str(s))
            .ok_or_else(|| error("invalid entry in `threadIds`"))?;
        if seen.insert(tid.to_owned()) {
            out.push(tid.to_owned());
        }
    }
    Ok(out)
}

fn spawn_forwarders(
    ctx: &Arc<ExternalMcpContext>,
    thread_ids: &[String],
) -> (mpsc::Receiver<WakeSignal>, AbortGuard) {
    let (tx, rx) = mpsc::channel(32);
    let mut handles = Vec::with_capacity(thread_ids.len());
    for (idx, tid) in thread_ids.iter().enumerate() {
        // Subscribe synchronously before the initial snapshot so no wake event is missed.
        let mut sub = ctx.shell.subscribe_thread(tid);
        let tx = tx.clone();
        handles.push(tokio::spawn(async move {
            loop {
                match sub.recv().await {
                    Ok(ev) => {
                        let seq = u64::try_from(ev.sequence.as_i64()).unwrap_or(0);
                        let deleted = ev.event.event_type == "thread.deleted";
                        if deleted || is_wake_event(&ev) {
                            let finished = ev.event.event_type == "run.updated";
                            let sig = WakeSignal::Event {
                                idx,
                                seq,
                                deleted,
                                finished,
                            };
                            if tx.send(sig).await.is_err() || deleted {
                                break;
                            }
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        if tx.send(WakeSignal::Lagged).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => {
                        let _ = tx.send(WakeSignal::Closed).await;
                        break;
                    }
                }
            }
        }));
    }
    (rx, AbortGuard(handles))
}

async fn load_batch_states(
    ctx: &Arc<ExternalMcpContext>,
    thread_ids: &[String],
    after_sequence: Option<u64>,
    require_all: bool,
) -> Result<Vec<Option<WatchState>>, McpError> {
    let (ctx, ids) = (Arc::clone(ctx), thread_ids.to_vec());
    tokio::task::spawn_blocking(move || {
        let mut out = Vec::with_capacity(ids.len());
        for tid in &ids {
            let state = load_enriched_state_sync(&ctx, tid, after_sequence)?;
            if require_all && state.is_none() {
                return Err(error(format!("Thread `{tid}` unavailable")));
            }
            out.push(state);
        }
        Ok(out)
    })
    .await
    .map_err(error)?
}

pub(super) async fn watch_threads(ctx: &Arc<ExternalMcpContext>, args: Value) -> ResultValue {
    let thread_ids = parse_thread_ids(&args)?;
    let wait_ms = optional_u64(&args, "waitMs")?
        .unwrap_or(DEFAULT_WAIT_MS)
        .clamp(0, MAX_WAIT_MS);
    let after_sequence = optional_u64(&args, "afterSequence")?;
    let mut wake = (wait_ms > 0).then(|| spawn_forwarders(ctx, &thread_ids));
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut deleted_seqs = vec![None; thread_ids.len()];
    let mut finished_flags = vec![false; thread_ids.len()];
    let mut states = load_batch_states(ctx, &thread_ids, after_sequence, true).await?;

    loop {
        let baseline: Vec<u64> = states
            .iter()
            .map(|s| s.as_ref().map_or(0, |w| w.sequence))
            .collect();
        let any_immediate = states.iter().any(Option::is_none)
            || states.iter().flatten().any(|s| {
                s.has_pending_approval
                    || s.has_pending_question
                    || (!s.active && after_sequence.is_none_or(|a| s.sequence > a))
            });
        let any_active = states.iter().flatten().any(|s| s.active);
        let Some((wake_rx, _guard)) = wake.as_mut() else {
            return build_batch_response(
                ctx,
                &thread_ids,
                states,
                &deleted_seqs,
                &finished_flags,
                after_sequence,
                false,
            );
        };
        if !any_active || any_immediate || Instant::now() >= deadline {
            return build_batch_response(
                ctx,
                &thread_ids,
                states,
                &deleted_seqs,
                &finished_flags,
                after_sequence,
                any_active && !any_immediate,
            );
        }
        let (mut timed_out, mut lagged) = (false, false);
        loop {
            match timeout_at(deadline, wake_rx.recv()).await {
                Ok(Some(WakeSignal::Event {
                    idx,
                    seq,
                    deleted,
                    finished,
                })) => {
                    if deleted {
                        deleted_seqs[idx] = Some(seq.max(baseline[idx]));
                        break;
                    }
                    if seq > baseline[idx] {
                        if finished {
                            finished_flags[idx] = true;
                        }
                        break;
                    }
                }
                Ok(Some(WakeSignal::Lagged)) => {
                    lagged = true;
                    break;
                }
                Ok(Some(WakeSignal::Closed)) | Ok(None) => break,
                Err(_) => {
                    timed_out = true;
                    break;
                }
            }
        }
        let next = load_batch_states(ctx, &thread_ids, after_sequence, false).await?;
        if lagged && !batch_projection_changed(&states, &next) {
            states = next;
            continue;
        }
        return build_batch_response(
            ctx,
            &thread_ids,
            next,
            &deleted_seqs,
            &finished_flags,
            after_sequence,
            timed_out,
        );
    }
}

fn batch_projection_changed(previous: &[Option<WatchState>], next: &[Option<WatchState>]) -> bool {
    previous
        .iter()
        .zip(next)
        .any(|(before, after)| match (before, after) {
            (Some(before), Some(after)) => after.projection_changed_since(before),
            _ => true,
        })
}

fn build_batch_response(
    ctx: &ExternalMcpContext,
    thread_ids: &[String],
    states: Vec<Option<WatchState>>,
    deleted_seqs: &[Option<u64>],
    finished_flags: &[bool],
    after_sequence: Option<u64>,
    timed_out: bool,
) -> ResultValue {
    let mut threads = Vec::with_capacity(thread_ids.len());
    for (idx, (tid, state_opt)) in thread_ids.iter().zip(states).enumerate() {
        if let Some(seq) = deleted_seqs[idx] {
            threads.push(deleted_watch_payload(tid, seq, after_sequence));
        } else if let Some(state) = state_opt {
            let mut entry = state.into_response(timed_out);
            if finished_flags[idx] && entry["wakeReason"] == "immediate" {
                entry["wakeReason"] = json!("terminal");
            }
            threads.push(entry);
        } else {
            threads.push(deleted_watch_payload(
                tid,
                thread_sequence(ctx, tid, ctx.shell.current_sequence())?,
                after_sequence,
            ));
        }
    }
    let sequence = threads
        .iter()
        .filter_map(|t| t["sequence"].as_u64())
        .max()
        .unwrap_or_default();
    let changed = threads.iter().any(|t| t["changed"] == true);
    let any_active = threads
        .iter()
        .any(|t| t["deleted"] != true && !t["activeRun"].is_null());
    let has = |r: &str| threads.iter().any(|t| t["wakeReason"].as_str() == Some(r));
    let wake_reason = if has("question") {
        "question"
    } else if has("approval") {
        "approval"
    } else if has("deleted") {
        "deleted"
    } else if threads
        .iter()
        .any(|t| t["wakeReason"] == "terminal" && (!any_active || t["changed"] == true))
    {
        "terminal"
    } else if !any_active {
        "idle"
    } else if timed_out {
        "timeout"
    } else {
        "immediate"
    };
    fit_batch_watch_budget(json!({
        "threads": threads, "sequence": sequence, "changed": changed,
        "timedOut": wake_reason == "timeout", "wakeReason": wake_reason, "truncated": false
    }))
}

#[path = "watch_projection.rs"]
mod projection;
pub(super) use projection::enrich;

fn trim_watch_entry_phase(entry: &mut Value, phase: u8) -> bool {
    match phase {
        0 => {
            let cut = entry["assistantSummary"]["text"]
                .as_str()
                .filter(|t| t.len() > 128)
                .map(|t| truncate_utf8(t, (t.len() / 2).max(128)).0);
            let Some(next) = cut else { return false };
            entry["assistantSummary"]["text"] = json!(next);
            entry["assistantSummary"]["truncated"] = json!(true);
            true
        }
        1 => entry["subagents"]
            .as_array_mut()
            .and_then(Vec::pop)
            .is_some(),
        2 => {
            if entry["assistantSummary"]["text"]
                .as_str()
                .is_some_and(|t| !t.is_empty())
            {
                entry["assistantSummary"]["text"] = json!("");
                entry["assistantSummary"]["truncated"] = json!(true);
                return true;
            }
            if let Some(list) = entry["pendingApprovals"].as_array_mut()
                && !list.is_empty()
            {
                let mut stripped = false;
                for p in list.iter_mut() {
                    if let Some(obj) = p.as_object_mut() {
                        for k in WATCH_PROMPT_EXTRA_KEYS {
                            stripped |= obj.remove(k).is_some();
                        }
                    }
                }
                return stripped || list.pop().is_some();
            }
            false
        }
        3 => entry["plan"]["steps"].as_array_mut().is_some_and(|steps| {
            steps.iter_mut().rev().any(|s| {
                s.as_object_mut()
                    .and_then(|o| o.remove("subtitle"))
                    .is_some()
            }) || steps.pop().is_some()
        }),
        _ => false,
    }
}

pub(super) fn fit_single_watch_budget(mut payload: Value) -> ResultValue {
    while !super::super::response::fits(&payload)? {
        if !(0..=3).any(|p| trim_watch_entry_phase(&mut payload, p)) {
            break;
        }
    }
    Ok(payload)
}

fn fit_batch_watch_budget(mut payload: Value) -> ResultValue {
    while !super::super::response::fits(&payload)? {
        let mut changed = false;
        if let Some(threads) = payload["threads"].as_array_mut() {
            let mut order: Vec<(usize, usize)> = threads
                .iter()
                .enumerate()
                .filter_map(|(i, t)| Some((i, serde_json::to_vec(t).ok()?.len())))
                .collect();
            order.sort_unstable_by_key(|a| std::cmp::Reverse(a.1));
            'outer: for phase in 0..=3 {
                for &(idx, _) in &order {
                    if trim_watch_entry_phase(&mut threads[idx], phase) {
                        changed = true;
                        break 'outer;
                    }
                }
            }
        }
        if !changed {
            break;
        }
        payload["truncated"] = json!(true);
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(thread: &str, seq: u64, child_status: &str, step: &str) -> WatchState {
        let snapshot = json!({"projection":{
            "runs":[{"id":"parent","status":"running","ordinal":1}],
            "subagents":[{"id":"child","status":child_status}]
        }});
        let mut state = build_watch_state(thread, &snapshot, seq, Some(10));
        state.payload["plan"] = json!({"steps":[{"step":"build","status":step}]});
        state
    }

    #[test]
    fn lagged_watch_wakes_for_projection_changes_but_not_sequence_alone() {
        let before = running("b", 10, "running", "in_progress");
        let unchanged = running("b", 20, "running", "in_progress");
        assert!(!unchanged.projection_changed_since(&before));
        let baseline = [Some(running("a", 8, "running", "pending")), Some(before)];
        let refreshed = |state| [Some(running("a", 18, "running", "pending")), state];
        assert!(!batch_projection_changed(
            &baseline,
            &refreshed(Some(unchanged))
        ));
        assert!(batch_projection_changed(&baseline, &refreshed(None)));
        for next in [
            running("b", 20, "completed", "in_progress"),
            running("b", 20, "running", "completed"),
        ] {
            assert!(next.should_wait());
            assert!(batch_projection_changed(&baseline, &refreshed(Some(next))));
        }
    }
}
