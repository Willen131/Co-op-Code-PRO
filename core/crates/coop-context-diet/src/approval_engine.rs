//! @layer L2
//! @purpose DelegatedApprovalEngine with review limits, redline scanner, payload escaping and wake batching
//! @invariants Max 10 parent reviews; halt after 3 consecutive declines; escapes < and > in untrusted wake payloads
//! @public-surface MAX_PARENT_APPROVAL_REVIEWS, MAX_CONSECUTIVE_DECLINES, ApprovalRequestKind, ChildApprovalStatus, ReviewDecision, ApprovalHistoryEntry, ApprovalRequestContext, EligibilityOutcome, BatchWakeAction, ParentReconcileInput, ReconcileAction, DelegatedApprovalEngine, active_local_review, evaluate_delegated_approval_eligibility, scan_high_risk_redlines, escape_untrusted_approval_payload, format_untrusted_child_approval_wake

use std::collections::{BTreeMap, HashMap};

use coop_primitives::{InteractionMode, ProjectId, RuntimeMode, ThreadId};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

pub use crate::approval_redlines::scan_high_risk_redlines;
use crate::delegation::ApprovalDelegation;

pub const MAX_PARENT_APPROVAL_REVIEWS: usize = 10;
pub const MAX_CONSECUTIVE_DECLINES: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalRequestKind {
    Command,
    FileChange,
    UserInput,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildApprovalStatus {
    Idle,
    Pending,
    Running,
    Waiting,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approve,
    Decline,
    Escalate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalHistoryEntry {
    pub resolved_by_parent_agent: bool,
    pub decision: ReviewDecision,
}

#[derive(Debug, Clone)]
pub struct ApprovalRequestContext {
    pub origin_app_owned: bool,
    pub is_remote_child: bool,
    pub has_child_thread_id: bool,
    pub cancelled: bool,
    pub has_terminal_result: bool,
    pub approval_delegation: ApprovalDelegation,
    pub completion_delivery_disposed: bool,
    pub task_status: ChildApprovalStatus,
    pub request_pending: bool,
    pub request_live_capable: bool,
    pub kind: ApprovalRequestKind,
    pub has_matching_item: bool,
    pub has_app_name: bool,
    pub has_full_access_override: bool,
    pub child_archived_or_deleted: bool,
    pub child_read_only: bool,
    pub child_project_id: ProjectId,
    pub parent_project_id: ProjectId,
    pub parent_is_subagent: bool,
    pub parent_read_only: bool,
    pub parent_archived_or_deleted: bool,
    pub parent_runtime_mode: RuntimeMode,
    pub parent_interaction_mode: InteractionMode,
    pub managed_max_runtime_mode: Option<RuntimeMode>,
    pub history: Vec<ApprovalHistoryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EligibilityOutcome {
    Eligible,
    Ineligible { reason: String },
}

pub fn active_local_review(ctx: &ApprovalRequestContext) -> bool {
    ctx.origin_app_owned
        && !ctx.is_remote_child
        && ctx.has_child_thread_id
        && !ctx.cancelled
        && !ctx.has_terminal_result
        && ctx.approval_delegation == ApprovalDelegation::Parent
        && !ctx.completion_delivery_disposed
        && matches!(
            ctx.task_status,
            ChildApprovalStatus::Idle
                | ChildApprovalStatus::Pending
                | ChildApprovalStatus::Running
                | ChildApprovalStatus::Waiting
        )
}

pub fn evaluate_delegated_approval_eligibility(ctx: &ApprovalRequestContext) -> EligibilityOutcome {
    let deny = |msg: &str| EligibilityOutcome::Ineligible {
        reason: msg.to_owned(),
    };
    if !ctx.request_pending
        || !ctx.request_live_capable
        || !matches!(
            ctx.kind,
            ApprovalRequestKind::Command | ApprovalRequestKind::FileChange
        )
    {
        return deny("Requires a pending live command or file change");
    }
    if !ctx.has_matching_item || ctx.has_app_name || ctx.has_full_access_override {
        return deny("Missing or protected approval details");
    }
    if !active_local_review(ctx) {
        return deny("Task does not allow local parent review");
    }
    if ctx.child_archived_or_deleted || ctx.child_read_only {
        return deny("Child inactive or read-only");
    }
    if ctx.parent_project_id != ctx.child_project_id
        || ctx.parent_is_subagent
        || ctx.parent_read_only
        || ctx.parent_archived_or_deleted
        || ctx.parent_runtime_mode != RuntimeMode::FullAccess
        || ctx.parent_interaction_mode != InteractionMode::Default
    {
        return deny("Parent lacks full access in this project");
    }
    if ctx
        .managed_max_runtime_mode
        .is_some_and(|max| max != RuntimeMode::FullAccess)
    {
        return deny("Managed policy limits full access");
    }
    let parent_history: Vec<&ApprovalHistoryEntry> = ctx
        .history
        .iter()
        .filter(|e| e.resolved_by_parent_agent)
        .collect();
    if parent_history.len() >= MAX_PARENT_APPROVAL_REVIEWS {
        return deny("Parent review limit reached");
    }
    if parent_history.len() >= MAX_CONSECUTIVE_DECLINES
        && parent_history[parent_history.len() - MAX_CONSECUTIVE_DECLINES..]
            .iter()
            .all(|e| e.decision == ReviewDecision::Decline)
    {
        return deny("Three consecutive declines");
    }
    EligibilityOutcome::Eligible
}







pub fn escape_untrusted_approval_payload(raw: &str) -> String {
    raw.replace('<', r"\u003c").replace('>', r"\u003e")
}

pub fn format_untrusted_child_approval_wake(
    child_thread_id: &ThreadId,
    request_id: &str,
    kind: ApprovalRequestKind,
    prompt: &str,
    reason: Option<&str>,
) -> String {
    let escaped_prompt = escape_untrusted_approval_payload(prompt);
    let escaped_reason = reason
        .map(escape_untrusted_approval_payload)
        .unwrap_or_default();
    let kind_str = match kind {
        ApprovalRequestKind::Command => "command",
        ApprovalRequestKind::FileChange => "file-change",
        ApprovalRequestKind::UserInput => "user_input",
        ApprovalRequestKind::Other => "other",
    };
    let mut inner = format!(
        "childThreadId: {}\nrequestId: {}\nkind: {}\nprompt: {}",
        escape_untrusted_approval_payload(child_thread_id.as_str()),
        escape_untrusted_approval_payload(request_id),
        kind_str,
        escaped_prompt
    );
    if !escaped_reason.is_empty() {
        inner.push_str("\nreason: ");
        inner.push_str(&escaped_reason);
    }
    format!(
        "Child subagent requires approval review. Call coop_child_approval to inspect and decide.\n<untrusted_child_approval_request>\n{inner}\n</untrusted_child_approval_request>"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchWakeAction {
    Escalate { reason: String },
    DeferredWhileBlockingWait,
    CoalescedIntoExistingWake { wake_message_id: String },
    DispatchWake { wake_message_id: String, payload: String },
}

#[derive(Debug, Clone)]
pub struct ParentReconcileInput {
    pub parent_thread_id: ThreadId,
    pub parent_blocking_wait_active: bool,
    pub parent_run_ended_without_decision: bool,
    pub active_review_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileAction {
    CancelQueuedWake { wake_message_id: String },
    EscalateAbandoned { wake_key: String, reason: String },
    DispatchCatchUpWake { wake_message_id: String, wake_keys: Vec<String> },
}

#[derive(Default)]
pub struct DelegatedApprovalEngine {
    /// parent_thread_id -> (wake_key -> Option<wake_message_id>; None means deferred)
    batches: Mutex<HashMap<ThreadId, BTreeMap<String, Option<String>>>>,
}

impl DelegatedApprovalEngine {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn process_review_request(
        &self,
        parent_thread_id: ThreadId,
        child_thread_id: &ThreadId,
        wake_key: String,
        ctx: &ApprovalRequestContext,
        workspace_root: &str,
        prompt: Option<&str>,
        reason: Option<&str>,
        detail: Option<&str>,
        parent_blocking_wait_active: bool,
    ) -> BatchWakeAction {
        if let EligibilityOutcome::Ineligible { reason } =
            evaluate_delegated_approval_eligibility(ctx)
        {
            return BatchWakeAction::Escalate { reason };
        }
        if let Some(redline) =
            scan_high_risk_redlines(workspace_root, ctx.kind, prompt, reason, detail)
        {
            return BatchWakeAction::Escalate {
                reason: redline.to_owned(),
            };
        }

        let mut guard = self.batches.lock();
        let entry = guard.entry(parent_thread_id).or_default();
        if parent_blocking_wait_active {
            entry.insert(wake_key, None);
            return BatchWakeAction::DeferredWhileBlockingWait;
        }
        if let Some(existing_msg) = entry.values().flatten().next().cloned() {
            entry.insert(wake_key, Some(existing_msg.clone()));
            return BatchWakeAction::CoalescedIntoExistingWake {
                wake_message_id: existing_msg,
            };
        }
        let wake_message_id = format!("message:delegated-approval:{wake_key}");
        entry.insert(wake_key.clone(), Some(wake_message_id.clone()));
        let payload = format_untrusted_child_approval_wake(
            child_thread_id,
            &wake_key,
            ctx.kind,
            prompt.unwrap_or(""),
            reason,
        );
        BatchWakeAction::DispatchWake {
            wake_message_id,
            payload,
        }
    }

    pub fn reconcile_parent(&self, input: &ParentReconcileInput) -> Vec<ReconcileAction> {
        let mut guard = self.batches.lock();
        let Some(entry) = guard.get_mut(&input.parent_thread_id) else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        let mut stale_keys = Vec::new();
        let mut cancelled_wakes = Vec::new();

        for (key, wake_opt) in entry.iter() {
            if !input.active_review_keys.contains(key) {
                stale_keys.push(key.clone());
                if let Some(wake_id) = wake_opt
                    && !cancelled_wakes.contains(wake_id)
                {
                    cancelled_wakes.push(wake_id.clone());
                }
            }
        }
        for key in stale_keys {
            entry.remove(&key);
        }
        for wake_id in cancelled_wakes {
            let still_referenced = entry.values().any(|v| v.as_deref() == Some(wake_id.as_str()));
            if !still_referenced {
                actions.push(ReconcileAction::CancelQueuedWake {
                    wake_message_id: wake_id,
                });
            }
        }
        if input.parent_run_ended_without_decision {
            let abandoned: Vec<String> = entry.keys().cloned().collect();
            entry.clear();
            for wake_key in abandoned {
                actions.push(ReconcileAction::EscalateAbandoned {
                    wake_key,
                    reason: String::from("Parent run ended without a decision"),
                });
            }
            return actions;
        }
        if !input.parent_blocking_wait_active && !entry.is_empty() {
            let has_live_wake = entry.values().any(Option::is_some);
            if !has_live_wake
                && let Some(first_key) = entry.keys().next().cloned()
            {
                let wake_message_id = format!("message:delegated-approval:{first_key}");
                let keys: Vec<String> = entry.keys().cloned().collect();
                for val in entry.values_mut() {
                    *val = Some(wake_message_id.clone());
                }
                actions.push(ReconcileAction::DispatchCatchUpWake {
                    wake_message_id,
                    wake_keys: keys,
                });
            }
        }
        actions
    }

    pub fn pending_count_for_parent(&self, parent_thread_id: &ThreadId) -> usize {
        self.batches
            .lock()
            .get(parent_thread_id)
            .map_or(0, BTreeMap::len)
    }
}
