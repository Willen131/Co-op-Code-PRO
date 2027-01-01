//! Per-thread <1ms lazy orphan settlement and watermark-fenced background sweep.
//! Point queries use baseline thread_id indexes; sweeps never touch post-boot rows.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use coop_sqlite::{SqliteError, SqliteKernel};
use rusqlite::{Connection, Transaction};

use super::boot_fence::BootRecoveryFence;
use super::{
    ACTIVE, ACTIVE_PROVIDER_SESSIONS, ACTIVE_PROVIDER_THREADS, TRANSIENT_OUTBOX_TYPES, requests,
    settle,
};
use crate::event_sink::{CommitCommandInput, EventSink};

const SWEEP_THREAD_BATCH: usize = 16;

fn thread_has_post_boot_events(
    db: &Connection,
    tid: &str,
    boot_max_sequence: i64,
) -> Result<bool, SqliteError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM orchestration_events \
         WHERE aggregate_kind='thread' AND stream_id=?1 AND sequence>?2
           AND NOT (actor_kind='system' AND (coalesce(command_id,'') GLOB 'recover-bg:*'
                OR coalesce(command_id,'') GLOB 'recover-lazy:*')))",
        (tid, boot_max_sequence),
        |r| r.get(0),
    )?)
}

fn thread_has_active_orphans(db: &Connection, tid: &str) -> Result<bool, SqliteError> {
    let orphan_requests = requests::orphan_threads(true);
    Ok(db.query_row(
        &format!(
            "SELECT \
             EXISTS({orphan_requests}) OR EXISTS(SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status IN {ACTIVE}) \
             OR EXISTS(SELECT 1 FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1 AND status IN {ACTIVE}) \
             OR EXISTS(SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL) \
             OR EXISTS(SELECT 1 FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL) \
             OR EXISTS(SELECT 1 FROM orchestration_v2_effect_outbox WHERE thread_id=?1 AND status IN ('pending','running') AND effect_type IN {TRANSIENT_OUTBOX_TYPES}) \
             OR EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1 AND status IN {ACTIVE_PROVIDER_THREADS}) \
             OR EXISTS(SELECT 1 FROM orchestration_v2_projection_provider_sessions WHERE thread_id=?1 AND status IN {ACTIVE_PROVIDER_SESSIONS})"
        ),
        [tid],
        |r| r.get(0),
    )?)
}

pub(super) fn request_threads(db: &Connection) -> Result<BTreeSet<String>, SqliteError> {
    let mut stmt = db.prepare(&requests::orphan_threads(false))?;
    Ok(stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?)
}

pub(super) fn settle_requests(
    tx: &Transaction<'_>,
    tid: &str,
    now: &str,
    prefix: &str,
) -> Result<Option<crate::event_sink::CommitTxOutput>, SqliteError> {
    settle_single_run_tx(tx, tid, None, now, prefix)
}

pub(super) fn recovery_input(tid: &str, now: &str, prefix: &str) -> CommitCommandInput {
    CommitCommandInput {
        command_id: format!("{prefix}:{:032x}", rand::random::<u128>()),
        command_type: "run.interrupt".into(),
        aggregate_kind: "thread".into(),
        aggregate_id: tid.to_owned(),
        occurred_at: now.to_owned(),
        actor_kind: "system".into(),
        events: vec![],
        effects: vec![],
        cancel_outbox: None,
        barrier_threads: vec![],
    }
}

fn settle_single_run_tx(
    tx: &Transaction<'_>,
    tid: &str,
    run_id: Option<&str>,
    now: &str,
    prefix: &str,
) -> Result<Option<crate::event_sink::CommitTxOutput>, SqliteError> {
    let mut input = recovery_input(tid, now, prefix);
    if let Some(run_id) = run_id {
        settle(tx, &mut input, run_id, None)?;
    } else {
        requests::orphans(tx, &mut input)?;
    }
    if input.events.is_empty() {
        return Ok(None);
    }
    Ok(Some(EventSink::stage_command(tx, input, None, None)?))
}

fn cancel_outbox_pk(
    tx: &Transaction<'_>,
    fence: &BootRecoveryFence,
    now: &str,
    outbox_now: &str,
    effect_id: &str,
) -> Result<Option<crate::event_sink::CommitTxOutput>, SqliteError> {
    use super::steering::{CANCEL, RETURN_STEER, UNKNOWN, stage};
    if fence.is_live_effect(effect_id) {
        return Ok(None);
    }
    // Cover the gap between COMMIT and record_live_commit, including eventless inserts.
    // Keep the receipt check because pruning can let SQLite reuse a rowid.
    let mut stmt = tx.prepare_cached(&format!(
        "{CANCEL} AND effect_id=?3 AND rowid<=?4 AND effect_type IN {TRANSIENT_OUTBOX_TYPES}
           AND NOT EXISTS (SELECT 1 FROM orchestration_command_receipts r
             WHERE r.command_id=orchestration_v2_effect_outbox.command_id AND r.result_sequence>?5)
         {RETURN_STEER}"
    ))?;
    let mut rows = stmt.query((
        outbox_now,
        UNKNOWN,
        effect_id,
        fence.boot_max_outbox_rowid,
        fence.boot_max_sequence(),
    ))?;
    match rows.next()? {
        Some(row) => stage(tx, now, row),
        None => Ok(None),
    }
}

fn idle_provider_thread_pk(
    tx: &Transaction<'_>,
    now: &str,
    pt_id: &str,
) -> Result<(), SqliteError> {
    tx.execute(
        &format!(
            "UPDATE orchestration_v2_projection_provider_threads \
             SET status='idle',updated_at=?1,\
             payload_json=json_set(payload_json,'$.status','idle','$.updatedAt',?1,'$.pendingBackgroundTasks',json('[]')) \
             WHERE provider_thread_id=?2 AND status IN {ACTIVE_PROVIDER_THREADS}"
        ),
        (now, pt_id),
    )?;
    Ok(())
}

fn stop_provider_session_pk(
    tx: &Transaction<'_>,
    now: &str,
    ps_id: &str,
) -> Result<(), SqliteError> {
    tx.execute(
        &format!(
            "UPDATE orchestration_v2_projection_provider_sessions \
             SET status='stopped',updated_at=?1,\
             payload_json=json_set(payload_json,'$.status','stopped','$.updatedAt',?1) \
             WHERE provider_session_id=?2 AND status IN {ACTIVE_PROVIDER_SESSIONS}"
        ),
        (now, ps_id),
    )?;
    Ok(())
}

pub(super) fn settle_thread_lazy(
    sink: &EventSink,
    tid: &str,
    fence: &Arc<BootRecoveryFence>,
) -> Result<(), SqliteError> {
    if fence.is_completed() || fence.is_thread_settled(tid) {
        return Ok(());
    }
    let dirty = sink
        .kernel()
        .read(|db| thread_has_active_orphans(db, tid))?;
    if !dirty {
        fence.mark_thread_settled(tid);
        return Ok(());
    }
    let tid_owned = tid.to_owned();
    let fence_c = Arc::clone(fence);
    // Two callbacks sharing a SQLite group commit cannot both acquire the publication lane.
    let serial = sink.writes.serial.lock();
    let lane = sink.publish_lane().clone();
    let committed = sink.kernel().submit_write(move |tx| {
        if fence_c.is_completed() || fence_c.is_thread_settled(&tid_owned) {
            return Ok(None);
        }
        if thread_has_post_boot_events(tx, &tid_owned, fence_c.boot_max_sequence())? {
            return Ok(None);
        }
        let now: String =
            tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| r.get(0))?;
        let outbox_now =
            crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(&now);
        let mut run_stmt = tx.prepare(&format!(
            "SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND status IN {ACTIVE} \
             UNION SELECT run_id FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1 AND status IN {ACTIVE} \
             UNION SELECT run_id FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL \
             UNION SELECT run_id FROM orchestration_v2_projection_subagents WHERE thread_id=?1 AND origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL"
        ))?;
        let run_ids: Vec<String> = run_stmt
            .query_map([&tid_owned], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(run_stmt);
        let mut staged = Vec::new();
        let mut out_stmt = tx.prepare(&format!(
            "SELECT effect_id FROM orchestration_v2_effect_outbox \
             WHERE thread_id=?1 AND status IN ('pending','running') AND effect_type IN {TRANSIENT_OUTBOX_TYPES}"
        ))?;
        let effects: Vec<String> = out_stmt
            .query_map([&tid_owned], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(out_stmt);
        for eid in effects {
            staged.extend(cancel_outbox_pk(tx, &fence_c, &now, &outbox_now, &eid)?);
        }
        for run_id in run_ids {
            if fence_c.is_live_run(&run_id) {
                continue;
            }
            if let Some(out) = settle_single_run_tx(tx, &tid_owned, Some(&run_id), &now, "recover-lazy")? {
                staged.push(out);
            }
        }
        if let Some(out) = settle_requests(tx, &tid_owned, &now, "recover-lazy")? {
            staged.push(out);
        }
        let mut pt_stmt = tx.prepare(&format!(
            "SELECT provider_thread_id FROM orchestration_v2_projection_provider_threads \
             WHERE thread_id=?1 AND status IN {ACTIVE_PROVIDER_THREADS}"
        ))?;
        let pts: Vec<String> = pt_stmt
            .query_map([&tid_owned], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(pt_stmt);
        for pt_id in pts {
            if !fence_c.is_live_provider_thread(&pt_id) {
                idle_provider_thread_pk(tx, &now, &pt_id)?;
            }
        }
        let mut ps_stmt = tx.prepare(&format!(
            "SELECT provider_session_id FROM orchestration_v2_projection_provider_sessions \
             WHERE thread_id=?1 AND status IN {ACTIVE_PROVIDER_SESSIONS}"
        ))?;
        let pss: Vec<String> = ps_stmt
            .query_map([&tid_owned], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(ps_stmt);
        for ps_id in pss {
            if !fence_c.is_live_provider_session(&ps_id) {
                stop_provider_session_pk(tx, &now, &ps_id)?;
            }
        }
        let guard = (!staged.is_empty()).then(|| lane.acquire_blocking());
        Ok(Some((guard, staged)))
    })?;
    fence.mark_thread_settled(tid);
    if let Some((lane_guard, staged)) = committed {
        let mut results = Vec::with_capacity(staged.len());
        for out in staged {
            let (res, _, _) = sink.publish_staged(out, false);
            results.push(res);
        }
        drop(lane_guard);
        drop(serial);
        for res in &results {
            sink.notify_async_observer(res);
        }
    }
    Ok(())
}

#[derive(Default)]
struct SweepCandidates {
    requests: BTreeSet<String>,
    runs: BTreeMap<String, Vec<String>>,
    outbox: BTreeMap<String, Vec<String>>,
    provider_threads: BTreeMap<Option<String>, Vec<String>>,
    provider_sessions: BTreeMap<Option<String>, Vec<String>>,
}

impl SweepCandidates {
    fn is_empty(&self) -> bool {
        self.requests.is_empty()
            && self.runs.is_empty()
            && self.outbox.is_empty()
            && self.provider_threads.is_empty()
            && self.provider_sessions.is_empty()
    }
}

fn discover_candidates(
    kernel: &SqliteKernel,
    cancel: &AtomicBool,
) -> Result<Option<SweepCandidates>, SqliteError> {
    let mut out = SweepCandidates::default();
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    let runs: Vec<(String, String)> = kernel.read(|db| {
        let mut stmt = db.prepare(&format!(
            "SELECT thread_id,run_id FROM orchestration_v2_projection_runs WHERE status IN {ACTIVE} \
             UNION SELECT thread_id,run_id FROM orchestration_v2_projection_run_attempts WHERE status IN {ACTIVE} \
             UNION SELECT thread_id,run_id FROM orchestration_v2_projection_turn_items WHERE type='compaction' AND status IN {ACTIVE} AND run_id IS NOT NULL \
             UNION SELECT thread_id,run_id FROM orchestration_v2_projection_subagents WHERE origin='provider_native' AND status IN {ACTIVE} AND run_id IS NOT NULL"
        ))?;
        Ok(stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    })?;
    for (tid, run_id) in runs {
        out.runs.entry(tid).or_default().push(run_id);
    }
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    out.requests = kernel.read(request_threads)?;
    let outbox: Vec<(String, String)> = kernel.read(|db| {
        let mut stmt = db.prepare(&format!(
            "SELECT thread_id,effect_id FROM orchestration_v2_effect_outbox \
             WHERE status IN ('pending','running') AND effect_type IN {TRANSIENT_OUTBOX_TYPES}"
        ))?;
        Ok(stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    })?;
    for (tid, eid) in outbox {
        out.outbox.entry(tid).or_default().push(eid);
    }
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    let pts: Vec<(Option<String>, String)> = kernel.read(|db| {
        let mut stmt = db.prepare(&format!(
            "SELECT thread_id,provider_thread_id FROM orchestration_v2_projection_provider_threads \
             WHERE status IN {ACTIVE_PROVIDER_THREADS}"
        ))?;
        Ok(stmt
            .query_map([], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?)
    })?;
    for (tid, pt_id) in pts {
        out.provider_threads.entry(tid).or_default().push(pt_id);
    }
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    let pss: Vec<(Option<String>, String)> = kernel.read(|db| {
        let mut stmt = db.prepare(&format!(
            "SELECT thread_id,provider_session_id FROM orchestration_v2_projection_provider_sessions \
             WHERE status IN {ACTIVE_PROVIDER_SESSIONS}"
        ))?;
        Ok(stmt
            .query_map([], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?)
    })?;
    for (tid, ps_id) in pss {
        out.provider_sessions.entry(tid).or_default().push(ps_id);
    }
    Ok(Some(out))
}

pub(super) fn run_fenced_sweep_cancellable(
    kernel: &SqliteKernel,
    fence: &Arc<BootRecoveryFence>,
    cancel: &AtomicBool,
) -> Result<usize, SqliteError> {
    if fence.is_completed() || cancel.load(Ordering::Acquire) {
        return Ok(0);
    }
    let Some(mut candidates) = discover_candidates(kernel, cancel)? else {
        return Ok(0);
    };
    if candidates.is_empty() {
        fence.mark_completed();
        return Ok(0);
    }
    let mut threads = std::mem::take(&mut candidates.requests);
    threads.extend(candidates.runs.keys().cloned());
    threads.extend(candidates.outbox.keys().cloned());
    threads.extend(candidates.provider_threads.keys().flatten().cloned());
    threads.extend(candidates.provider_sessions.keys().flatten().cloned());
    let thread_list: Vec<String> = threads.into_iter().collect();
    let mut settled_runs = 0usize;

    for chunk in thread_list.chunks(SWEEP_THREAD_BATCH) {
        if cancel.load(Ordering::Acquire) || fence.is_completed() {
            return Ok(settled_runs);
        }
        let batch_items: Vec<_> = chunk
            .iter()
            .map(|tid| {
                let runs = candidates.runs.remove(tid).unwrap_or_default();
                let outbox = candidates.outbox.remove(tid).unwrap_or_default();
                let pts = candidates
                    .provider_threads
                    .remove(&Some(tid.clone()))
                    .unwrap_or_default();
                let pss = candidates
                    .provider_sessions
                    .remove(&Some(tid.clone()))
                    .unwrap_or_default();
                (tid.clone(), runs, outbox, pts, pss)
            })
            .collect();
        let fence_c = Arc::clone(fence);
        let sink = fence.publisher.lock().upgrade();
        let serial = sink.as_ref().map(|s| s.writes.serial.lock());
        let lane = sink.as_ref().map(|s| s.publish_lane().clone());
        let (guard, staged, count) = kernel.submit_write(move |tx| {
            let now: String =
                tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                    r.get(0)
                })?;
            let outbox_now =
                crate::effect_outbox_store::effect_outbox_sql::normalize_outbox_ts_ms(&now);
            let mut staged = Vec::new();
            let mut count = 0;
            for (tid, runs, outbox, pts, pss) in batch_items {
                if fence_c.is_thread_settled(&tid) {
                    continue;
                }
                if thread_has_post_boot_events(tx, &tid, fence_c.boot_max_sequence())? {
                    continue;
                }
                for eid in outbox {
                    staged.extend(cancel_outbox_pk(tx, &fence_c, &now, &outbox_now, &eid)?);
                }
                for run_id in runs {
                    if fence_c.is_live_run(&run_id) {
                        continue;
                    }
                    if let Some(out) =
                        settle_single_run_tx(tx, &tid, Some(&run_id), &now, "recover-bg")?
                    {
                        count += 1;
                        staged.push(out);
                    }
                }
                if let Some(out) = settle_requests(tx, &tid, &now, "recover-bg")? {
                    staged.push(out);
                }
                for pt_id in pts {
                    if !fence_c.is_live_provider_thread(&pt_id) {
                        idle_provider_thread_pk(tx, &now, &pt_id)?;
                    }
                }
                for ps_id in pss {
                    if !fence_c.is_live_provider_session(&ps_id) {
                        stop_provider_session_pk(tx, &now, &ps_id)?;
                    }
                }
            }
            let guard = lane
                .filter(|_| !staged.is_empty())
                .map(|l| l.acquire_blocking());
            Ok((guard, staged, count))
        })?;
        for tid in chunk {
            fence.mark_thread_settled(tid);
        }
        settled_runs += count;
        if let Some(sink) = &sink {
            let results: Vec<_> = staged
                .into_iter()
                .map(|out| sink.publish_staged(out, false))
                .collect();
            drop(guard);
            drop(serial);
            for (result, count, cancelled) in results {
                sink.notify_outbox_hook(count, &cancelled);
                sink.notify_async_observer(&result);
            }
        }
    }

    let orphan_pts = candidates
        .provider_threads
        .remove(&None)
        .unwrap_or_default();
    let orphan_pss = candidates
        .provider_sessions
        .remove(&None)
        .unwrap_or_default();
    if (!orphan_pts.is_empty() || !orphan_pss.is_empty()) && !cancel.load(Ordering::Acquire) {
        let fence_c = Arc::clone(fence);
        kernel.submit_write(move |tx| {
            let now: String =
                tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
                    r.get(0)
                })?;
            for pt_id in orphan_pts {
                if !fence_c.is_live_provider_thread(&pt_id) {
                    idle_provider_thread_pk(tx, &now, &pt_id)?;
                }
            }
            for ps_id in orphan_pss {
                if !fence_c.is_live_provider_session(&ps_id) {
                    stop_provider_session_pk(tx, &now, &ps_id)?;
                }
            }
            Ok(())
        })?;
    }

    if !cancel.load(Ordering::Acquire) {
        fence.mark_completed();
    }
    Ok(settled_runs)
}
