//! @layer L2
//! @purpose Pure deterministic OrchestratorDecider covering all 77 server commands
//! @invariants Zero I/O; idempotent receipts; mode-ceiling refusals not recorded as rejected; 12 zero-event receipt-only cases
//! @public-surface OrchestratorDecider, CommandEnvelope, CommandReceipt, ReceiptStatus, DecisionOutcome, FollowUpTrigger, LockOrderPlan, release_unattended_holds, finalize_app_owned_subagent

pub mod handlers;
pub mod handlers_requests;
pub mod locks;
pub mod subagent;

use coop_contracts::{OrchestrationCommand, OrchestrationDomainEvent, is_known_server_command};
use coop_primitives::{EventSequence, RuntimeMode};
use serde::{Deserialize, Serialize};

use crate::error::OrchestratorError;
use crate::outbox::{OutboxDecision, OutboxEffectType};
use crate::projection::ThreadProjection;

pub use handlers::is_zero_event_allowed_command;
pub use locks::{
    LockOrderPlan, LockStep, LockTopology, SequentialReactionLocks, plan_locks_for_command,
    plan_run_update_locks,
};
pub use subagent::{
    MAX_DIAGNOSTIC_NAME_LENGTH, MAX_DIAGNOSTIC_REASON_LENGTH, MAX_DIAGNOSTIC_SUMMARY_LENGTH,
    SUBAGENT_EMPTY_RESULT_DIAGNOSTIC_TURN_ITEM_TYPES, SubagentFinalizationResult,
    SubagentRunOutcome, finalize_app_owned_subagent, is_completed_run_failure_item,
    release_unattended_holds, summarize_completed_run_failure,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReceiptStatus {
    Accepted,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandReceipt {
    pub command_id: String,
    pub thread_id: String,
    pub status: ReceiptStatus,
    pub result_sequence: EventSequence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowUpTrigger {
    StartNextQueuedRun,
    OfferDelegatedCompletionDeliveries,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandEnvelope {
    pub command_id: String,
    pub thread_id: String,
    pub command: OrchestrationCommand,
    pub occurred_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_receipt: Option<CommandReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runtime_mode_ceiling: Option<RuntimeMode>,
    #[serde(default)]
    pub parent_read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionOutcome {
    pub committed: bool,
    pub replayed: bool,
    pub zero_event_receipt_only: bool,
    pub receipt: CommandReceipt,
    pub events: Vec<OrchestrationDomainEvent>,
    pub effects: Vec<OutboxDecision>,
    pub cancel_effect_types: Vec<OutboxEffectType>,
    pub follow_ups: Vec<FollowUpTrigger>,
}

pub struct OrchestratorDecider;

impl OrchestratorDecider {
    /// Pure deterministic decider covering all 77 server commands (59 public + 18 internal).
    pub fn decide(
        state: &ThreadProjection,
        cmd: &CommandEnvelope,
    ) -> Result<DecisionOutcome, OrchestratorError> {
        if let Some(existing) = &cmd.existing_receipt {
            if existing.thread_id != cmd.thread_id {
                return Err(OrchestratorError::CommandIdConflict {
                    command_id: cmd.command_id.clone(),
                    expected_thread_id: existing.thread_id.clone(),
                    actual_thread_id: cmd.thread_id.clone(),
                });
            }
            if existing.status == ReceiptStatus::Rejected {
                return Err(OrchestratorError::PreviouslyRejected {
                    command_id: cmd.command_id.clone(),
                    error: existing
                        .error
                        .clone()
                        .unwrap_or_else(|| String::from("rejected")),
                });
            }
            let mut follow_ups = Vec::new();
            if matches!(
                cmd.command.command_type.as_str(),
                "queue.resume" | "queued-run.start"
            ) {
                follow_ups.push(FollowUpTrigger::StartNextQueuedRun);
            }
            return Ok(DecisionOutcome {
                committed: false,
                replayed: true,
                zero_event_receipt_only: false,
                receipt: existing.clone(),
                events: Vec::new(),
                effects: Vec::new(),
                cancel_effect_types: Vec::new(),
                follow_ups,
            });
        }

        if !is_known_server_command(&cmd.command.command_type) {
            return Err(OrchestratorError::UnknownCommand {
                command_type: cmd.command.command_type.clone(),
            });
        }

        handlers::dispatch_command(state, cmd)
    }
}
