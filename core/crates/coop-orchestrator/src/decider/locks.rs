//! @layer L2
//! @purpose Deadlock-free lock acquisition planner for orchestration commands and run-update reactions
//! @invariants Zero I/O; global deletion -> parent -> side chats -> descendants; source before target on fork; sequential non-nested child/parent on run update
//! @public-surface LockOrderPlan, LockStep, LockTopology, SequentialReactionLocks, plan_locks_for_command, plan_run_update_locks

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LockStep {
    GlobalDeletion,
    MessageIntake(String),
    SubagentParent(String),
    ThreadDispatch(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LockTopology {
    pub parent_thread_id: Option<String>,
    pub source_thread_id: Option<String>,
    pub target_thread_id: Option<String>,
    pub source_is_side_chat: bool,
    pub target_is_side_chat: bool,
    pub latest_stable_source: bool,
    pub side_chat_ids: Vec<String>,
    pub delegated_descendant_ids: Vec<String>,
    pub descendant_side_chat_ids: Vec<(String, Vec<String>)>,
    pub may_start_subagent_followup: bool,
    pub carries_continuation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LockOrderPlan {
    /// Source thread ID whose latest run capture must be awaited OUTSIDE all locks.
    pub await_latest_run_capture_outside_locks: Option<String>,
    /// Ordered non-reentrant locks to acquire from first to last.
    pub steps: Vec<LockStep>,
    /// For `thread.delete`, descendants deleted in reverse order before parent.
    pub deletion_execution_order: Vec<String>,
}

/// Enforces `handleRunUpdate` taking child lock and parent lock strictly sequentially, NEVER nested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequentialReactionLocks {
    pub first_child_lock: LockStep,
    pub second_parent_lock: Option<LockStep>,
}

impl SequentialReactionLocks {
    pub const fn is_nested(&self) -> bool {
        false
    }
}

pub fn plan_run_update_locks(
    child_thread_id: impl Into<String>,
    parent_thread_id: Option<String>,
) -> SequentialReactionLocks {
    let child = child_thread_id.into();
    let second = parent_thread_id
        .filter(|parent| parent != &child)
        .map(LockStep::ThreadDispatch);
    SequentialReactionLocks {
        first_child_lock: LockStep::ThreadDispatch(child),
        second_parent_lock: second,
    }
}

fn push_unique_dispatch(steps: &mut Vec<LockStep>, thread_id: &str) {
    let step = LockStep::ThreadDispatch(thread_id.to_owned());
    if !steps.contains(&step) {
        steps.push(step);
    }
}

/// Computes the exact deadlock-free lock acquisition order (`Orchestrator.ts:16531-17096`).
pub fn plan_locks_for_command(
    command_type: &str,
    thread_id: &str,
    topology: &LockTopology,
) -> LockOrderPlan {
    let mut plan = LockOrderPlan::default();
    match command_type {
        "thread.fork" => {
            if topology.latest_stable_source {
                plan.await_latest_run_capture_outside_locks = topology.source_thread_id.clone();
            }
            let skip_dual_lock = topology.target_is_side_chat && topology.source_is_side_chat;
            if let Some(source) = topology.source_thread_id.as_deref()
                && !skip_dual_lock
                && source != thread_id
            {
                push_unique_dispatch(&mut plan.steps, source);
            }
            let target = topology.target_thread_id.as_deref().unwrap_or(thread_id);
            push_unique_dispatch(&mut plan.steps, target);
        }
        "thread.merge_back" => {
            if topology.latest_stable_source {
                plan.await_latest_run_capture_outside_locks = topology.source_thread_id.clone();
            }
            push_unique_dispatch(&mut plan.steps, thread_id);
        }
        "thread.delete" => {
            plan.steps.push(LockStep::GlobalDeletion);
            push_unique_dispatch(&mut plan.steps, thread_id);
            for sc in &topology.side_chat_ids {
                push_unique_dispatch(&mut plan.steps, sc);
            }
            for desc in &topology.delegated_descendant_ids {
                push_unique_dispatch(&mut plan.steps, desc);
                if let Some((_, scs)) = topology
                    .descendant_side_chat_ids
                    .iter()
                    .find(|(id, _)| id == desc)
                {
                    for sc in scs {
                        push_unique_dispatch(&mut plan.steps, sc);
                    }
                }
            }
            let mut order: Vec<String> = topology
                .delegated_descendant_ids
                .iter()
                .rev()
                .cloned()
                .collect();
            order.push(thread_id.to_owned());
            plan.deletion_execution_order = order;
        }
        "thread.archive" | "thread.unarchive" => {
            push_unique_dispatch(&mut plan.steps, thread_id);
            for sc in &topology.side_chat_ids {
                push_unique_dispatch(&mut plan.steps, sc);
            }
        }
        "message.dispatch" => {
            plan.steps.push(LockStep::MessageIntake(thread_id.to_owned()));
            if topology.may_start_subagent_followup
                && let Some(parent) = topology.parent_thread_id.as_deref()
                && parent != thread_id
            {
                plan.steps.push(LockStep::SubagentParent(parent.to_owned()));
            }
            push_unique_dispatch(&mut plan.steps, thread_id);
        }
        "thread.metadata.update" if topology.carries_continuation => {
            plan.steps.push(LockStep::MessageIntake(thread_id.to_owned()));
            push_unique_dispatch(&mut plan.steps, thread_id);
        }
        "runtime-request.respond"
        | "runtime-request.parent-review.set"
        | "runtime-request.parent-review.takeover"
        | "runtime-request.parent-respond" => {
            if let Some(parent) = topology.parent_thread_id.as_deref()
                && parent != thread_id
            {
                plan.steps.push(LockStep::SubagentParent(parent.to_owned()));
            }
            push_unique_dispatch(&mut plan.steps, thread_id);
        }
        _ => push_unique_dispatch(&mut plan.steps, thread_id),
    }
    plan
}
