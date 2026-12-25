//! @layer L2
//! @purpose Thread/shell resume planners, shell trimming, 5s unchanged-shell skip, base64url history cursors, and deferredWork folding
//! @invariants Zero I/O; double prunedThrough check; base64url cursor <= 4096 chars; >150 deferrable items fold cleanly
//! @public-surface plan_thread_resume, plan_shell_resume, trim_shell_threads, UnchangedShellSkipper, ThreadHistoryCursor, encode_thread_history_cursor, decode_thread_history_cursor, fold_deferred_work_groups, select_history_page

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use coop_contracts::OrchestrationDomainEvent;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub use crate::paging_history::{
    HistoryPagePolicy, HistoryPageResult, ThreadHistoryCursor, decode_thread_history_cursor,
    encode_thread_history_cursor, fold_deferred_work_groups, select_history_page,
};
use crate::projection::OlderSettledSummary;

pub const THREAD_RESUME_MAX_REPLAY_EVENTS: usize = 128;
pub const THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES: usize = 1_048_576;
pub const SHELL_RESUME_MAX_GAP: u64 = 1_000;
pub const SHELL_REPLAY_PAYLOAD_BUDGET_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_CHANGED_AGGREGATES: usize = 50;
pub const NEWEST_SETTLED_KEPT: usize = 25;
pub const UNCHANGED_THREAD_SHELL_RESEND_MS: i64 = 5_000;
pub const SHELL_DEDUP_LRU_CAP: usize = 256;

pub const THREAD_HISTORY_MAX_USER_TURNS: usize = 10;
pub const OLDER_THREAD_USER_TURN_LIMIT: usize = 20;
pub const THREAD_HISTORY_MAX_ITEMS: usize = 75;
pub const THREAD_HISTORY_MAX_TURN_ITEMS: usize = 500;
pub const THREAD_HISTORY_MAX_ENCODED_BYTES: usize = 1_048_576;
pub const THREAD_HISTORY_MAX_RAW_TURNS: usize = 150;
pub const THREAD_HISTORY_INLINE_WORK_ITEM_LIMIT: usize = 150;
pub const THREAD_HISTORY_CURSOR_MAX_LENGTH: usize = 4_096;

pub const DEFERRED_WORK_ITEM_TYPES: [&str; 6] = [
    "command_execution",
    "reasoning",
    "file_change",
    "file_search",
    "web_search",
    "dynamic_tool",
];

pub const ACKNOWLEDGED_THREAD_EVENTS: [&str; 11] = [
    "thread.archived",
    "thread.unarchived",
    "thread.settled",
    "thread.unsettled",
    "thread.snoozed",
    "thread.unsnoozed",
    "thread.pinned",
    "thread.unpinned",
    "thread.visited",
    "thread.marked-unread",
    "thread.tags-updated",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadResumeInput {
    pub after_sequence: u64,
    pub high_water: u64,
    pub pruned_through_before: u64,
    pub pruned_through_after: u64,
    pub event_count: usize,
    pub raw_payload_bytes: usize,
    pub post_coalesce_encoded_bytes: usize,
    pub has_create_event: bool,
    pub has_existing_shell: bool,
    pub has_fork_history_replacement: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadSnapshotReason {
    AfterSequenceAheadOfHighWater,
    PrunedBeforeRead,
    PrunedAfterRead,
    ReplayEventCountExceeded,
    RawPayloadBudgetExceeded,
    RecreatedThread,
    PostCoalesceBudgetExceeded,
    ForkHistoryReplacement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadResumePlan {
    ReplayEvents,
    Snapshot(ThreadSnapshotReason),
}

/// Checks if a live event is a fork-history metadata replacement (`ws.ts:903-916`).
pub fn is_fork_history_replacement_event(event: &OrchestrationDomainEvent) -> bool {
    event.event_type == "thread.metadata-updated"
        && event.base.id.ends_with(",\"history\"]")
        && event.payload.get("forkHistoryAttachmentIds").is_some()
}

/// Thread resume & snapshot fallback planner (`ws.ts:788-1054`, `ThreadStream.ts:56-169`).
pub fn plan_thread_resume(input: &ThreadResumeInput) -> ThreadResumePlan {
    if input.after_sequence > input.high_water {
        return ThreadResumePlan::Snapshot(ThreadSnapshotReason::AfterSequenceAheadOfHighWater);
    }
    if input.after_sequence < input.high_water {
        if input.after_sequence < input.pruned_through_before {
            return ThreadResumePlan::Snapshot(ThreadSnapshotReason::PrunedBeforeRead);
        }
        if input.after_sequence < input.pruned_through_after {
            return ThreadResumePlan::Snapshot(ThreadSnapshotReason::PrunedAfterRead);
        }
    }
    if input.event_count > THREAD_RESUME_MAX_REPLAY_EVENTS {
        return ThreadResumePlan::Snapshot(ThreadSnapshotReason::ReplayEventCountExceeded);
    }
    if input.raw_payload_bytes > THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES {
        return ThreadResumePlan::Snapshot(ThreadSnapshotReason::RawPayloadBudgetExceeded);
    }
    if input.has_create_event && input.has_existing_shell {
        return ThreadResumePlan::Snapshot(ThreadSnapshotReason::RecreatedThread);
    }
    if input.post_coalesce_encoded_bytes > THREAD_RESUME_MAX_RAW_PAYLOAD_BYTES {
        return ThreadResumePlan::Snapshot(ThreadSnapshotReason::PostCoalesceBudgetExceeded);
    }
    if input.has_fork_history_replacement {
        return ThreadResumePlan::Snapshot(ThreadSnapshotReason::ForkHistoryReplacement);
    }
    ThreadResumePlan::ReplayEvents
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellResumeInput {
    pub after_sequence: u64,
    pub high_water: u64,
    pub pruned_through: u64,
    pub raw_payload_bytes: usize,
    pub change_log_covers_after_sequence: bool,
    pub changed_aggregate_count: usize,
    pub http_snapshot_fallback: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellResumePlan {
    Events,
    Changes,
    Snapshot,
    SnapshotRequired,
}

/// 3-mode shell resume planner (`ShellStream.ts:47-151`, `ShellChangeLog.ts:12-150`).
pub fn plan_shell_resume(input: &ShellResumeInput) -> ShellResumePlan {
    if input.after_sequence <= input.high_water {
        let gap = input.high_water.saturating_sub(input.after_sequence);
        if gap <= SHELL_RESUME_MAX_GAP
            && input.after_sequence >= input.pruned_through
            && input.raw_payload_bytes <= SHELL_REPLAY_PAYLOAD_BUDGET_BYTES
        {
            return ShellResumePlan::Events;
        }
        if input.change_log_covers_after_sequence
            && input.changed_aggregate_count <= MAX_CHANGED_AGGREGATES
        {
            return ShellResumePlan::Changes;
        }
    }
    if input.http_snapshot_fallback {
        ShellResumePlan::SnapshotRequired
    } else {
        ShellResumePlan::Snapshot
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellThreadSummary {
    pub id: String,
    pub project_id: Option<String>,
    pub parent_thread_id: Option<String>,
    pub is_subagent: bool,
    pub is_live: bool,
    pub is_settled: bool,
    pub is_pinned: bool,
    pub is_active_snoozed: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default)]
pub struct ShellTrimOptions {
    pub omit_idle_subagents: bool,
    pub omit_older_settled: bool,
    pub newest_settled_kept: Option<usize>,
    pub as_of_sequence: u64,
    pub remote_task_parent_ids: HashSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrimmedShellThreads {
    pub kept: Vec<ShellThreadSummary>,
    pub older_settled: Option<OlderSettledSummary>,
}

/// Trims idle subagents and older settled threads (`ShellStream.ts:245-418`, `NEWEST_SETTLED_KEPT = 25`).
pub fn trim_shell_threads(
    threads: &[ShellThreadSummary],
    opts: &ShellTrimOptions,
) -> TrimmedShellThreads {
    let mut subagent_parent_ids: HashSet<&str> = HashSet::new();
    for t in threads {
        if t.is_subagent
            && let Some(pid) = t.parent_thread_id.as_deref()
        {
            subagent_parent_ids.insert(pid);
        }
    }

    let mut stage1: Vec<ShellThreadSummary> = Vec::with_capacity(threads.len());
    let mut hidden_child_parents: HashSet<String> = HashSet::new();
    for t in threads {
        if opts.omit_idle_subagents && t.is_subagent {
            let keep = t.is_live
                || subagent_parent_ids.contains(t.id.as_str())
                || opts.remote_task_parent_ids.contains(&t.id);
            if !keep {
                if let Some(pid) = &t.parent_thread_id {
                    hidden_child_parents.insert(pid.clone());
                }
                continue;
            }
        }
        stage1.push(t.clone());
    }

    if !opts.omit_older_settled {
        return TrimmedShellThreads { kept: stage1, older_settled: None };
    }

    let limit = opts.newest_settled_kept.unwrap_or(NEWEST_SETTLED_KEPT);
    let mut settled_indices: Vec<usize> = stage1
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let protected = t.is_pinned
                || t.is_active_snoozed
                || t.is_live
                || hidden_child_parents.contains(&t.id)
                || opts.remote_task_parent_ids.contains(&t.id);
            (t.is_settled && !protected).then_some(i)
        })
        .collect();
    settled_indices.sort_by(|&a, &b| stage1[b].updated_at.cmp(&stage1[a].updated_at));

    let omitted_set: HashSet<usize> = settled_indices.into_iter().skip(limit).collect();
    if omitted_set.is_empty() {
        return TrimmedShellThreads { kept: stage1, older_settled: None };
    }

    let mut kept = Vec::with_capacity(stage1.len() - omitted_set.len());
    let mut counts_by_project: BTreeMap<String, usize> = BTreeMap::new();
    let mut newest_omitted_before: Option<String> = None;
    for (idx, t) in stage1.into_iter().enumerate() {
        if omitted_set.contains(&idx) {
            if let Some(pid) = &t.project_id {
                *counts_by_project.entry(pid.clone()).or_insert(0) += 1;
            }
            if newest_omitted_before
                .as_deref()
                .is_none_or(|cur| t.updated_at.as_str() > cur)
            {
                newest_omitted_before = Some(t.updated_at.clone());
            }
        } else {
            kept.push(t);
        }
    }
    TrimmedShellThreads {
        kept,
        older_settled: Some(OlderSettledSummary {
            before: newest_omitted_before,
            as_of_sequence: opts.as_of_sequence,
            total_count: omitted_set.len(),
            counts_by_project,
        }),
    }
}

/// Suppresses identical thread shell snapshots (ignoring `updatedAt`) for 5s (`SHELL_DEDUP_LRU_CAP = 256`).
#[derive(Debug, Clone)]
pub struct UnchangedShellSkipper {
    cap: usize,
    order: VecDeque<String>,
    seen: HashMap<String, ([u8; 32], i64)>,
}

impl Default for UnchangedShellSkipper {
    fn default() -> Self {
        Self::new()
    }
}

impl UnchangedShellSkipper {
    pub fn new() -> Self {
        Self {
            cap: SHELL_DEDUP_LRU_CAP,
            order: VecDeque::new(),
            seen: HashMap::new(),
        }
    }

    fn fingerprint(shell: &Value) -> [u8; 32] {
        let canonical = match shell.as_object() {
            Some(obj) => {
                let mut cloned: Map<String, Value> = obj.clone();
                cloned.remove("updatedAt");
                serde_json::to_vec(&Value::Object(cloned)).unwrap_or_default()
            }
            None => serde_json::to_vec(shell).unwrap_or_default(),
        };
        let digest = Sha256::digest(&canonical);
        let mut out = [0u8; 32];
        out.copy_from_slice(&digest);
        out
    }

    /// Returns `true` if this emission should be suppressed.
    pub fn should_skip(
        &mut self,
        thread_id: &str,
        shell: &Value,
        now_ms: i64,
        acknowledges_command: bool,
    ) -> bool {
        let digest = Self::fingerprint(shell);
        let suppress = if acknowledges_command {
            false
        } else {
            self.seen
                .get(thread_id)
                .is_some_and(|&(prev_hash, sent_at)| {
                    prev_hash == digest
                        && now_ms.saturating_sub(sent_at) < UNCHANGED_THREAD_SHELL_RESEND_MS
                })
        };
        if !suppress {
            if self.seen.contains_key(thread_id) {
                self.order.retain(|id| id != thread_id);
            } else if self.seen.len() >= self.cap
                && let Some(oldest) = self.order.pop_front()
            {
                self.seen.remove(&oldest);
            }
            self.order.push_back(thread_id.to_owned());
            self.seen.insert(thread_id.to_owned(), (digest, now_ms));
        }
        suppress
    }
}

