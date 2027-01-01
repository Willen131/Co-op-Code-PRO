//! Delegation request validation, mode lattice enforcement, relay 0..=3 handoff and 9-check parent review gate
//! MAX_DELEGATION_DEPTH = 4; relay_index monotonic 0..=3; read-only preset + full-access rejected (59b088b1)

use coop_primitives::{InteractionMode, ProjectId, RuntimeMode, ThreadId};
use serde::{Deserialize, Serialize};

use crate::error::ContextDietError;
use crate::tiered_gateway::McpMountTier;

pub use crate::approval_engine::{
    ApprovalHistoryEntry, ApprovalRequestContext, ApprovalRequestKind, BatchWakeAction,
    ChildApprovalStatus, DelegatedApprovalEngine, EligibilityOutcome, MAX_CONSECUTIVE_DECLINES,
    MAX_PARENT_APPROVAL_REVIEWS, ParentReconcileInput, ReconcileAction, ReviewDecision,
    active_local_review, escape_untrusted_approval_payload,
    evaluate_delegated_approval_eligibility, format_untrusted_child_approval_wake,
    scan_high_risk_redlines,
};

pub const MAX_DELEGATION_DEPTH: u8 = 4;
pub const MAX_RELAY_INDEX: u8 = 3;

pub const READ_ONLY_SUBAGENT_BRIEFING_GUARD: &str = concat!(
    "[Read-Only Sandbox Guard] This subagent runs in a strictly read-only sandbox. ",
    "Use only built-in tools to read files, list directories, and search. ",
    "External MCP tools (mcp_*), shell commands, terminal execution, writes, and edits are denied. ",
    "If a file is unreadable or a tool request is denied, explain what you could not access and why, ",
    "then report any findings you could verify. Always return a clear final text answer. Never leave the reply empty."
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDelegation {
    #[default]
    User,
    Parent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationIsolation {
    #[default]
    Shared,
    Worktree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationMode {
    #[default]
    Async,
    Wait,
}

#[derive(Debug, Clone)]
pub struct ParentDelegationContext {
    pub thread_id: ThreadId,
    pub project_id: ProjectId,
    pub active_run_owned_by_caller: bool,
    pub subagent_depth: u8,
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: InteractionMode,
    pub read_only: bool,
    pub is_external_client: bool,
    pub scope_read_only: bool,
    pub scope_subagent: bool,
    pub lineage_is_subagent: bool,
    pub mounted_tier: McpMountTier,
    pub managed_max_runtime_mode: Option<RuntimeMode>,
}

#[derive(Debug, Clone)]
pub struct RelaySourceContext {
    pub thread_id: ThreadId,
    pub project_id: ProjectId,
    pub parent_thread_id: Option<ThreadId>,
    pub deleted: bool,
    pub read_only: bool,
    pub prior_relay_index: u8,
    pub relay_root_thread_id: Option<ThreadId>,
    pub worktree_path: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PresetDelegationSpec {
    pub read_only: bool,
}

#[derive(Debug, Clone)]
pub struct DelegationRequestInput {
    pub parent: ParentDelegationContext,
    pub preset: Option<PresetDelegationSpec>,
    pub relay_source: Option<RelaySourceContext>,
    pub requested_relay_index: Option<i32>,
    pub requested_runtime_mode: Option<RuntimeMode>,
    pub requested_interaction_mode: Option<InteractionMode>,
    pub target_supported_runtime_modes: Vec<RuntimeMode>,
    pub requested_approval_delegation: ApprovalDelegation,
    pub requested_isolation: DelegationIsolation,
    pub mode: DelegationMode,
    pub verify_command: Option<String>,
    pub is_remote_target: bool,
    pub is_retry_of_accepted_delegation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedDelegation {
    pub effective_read_only: bool,
    pub effective_runtime_mode: RuntimeMode,
    pub effective_interaction_mode: InteractionMode,
    pub effective_approval_delegation: ApprovalDelegation,
    pub effective_isolation: DelegationIsolation,
    pub relay_index: u8,
    pub relay_root_thread_id: Option<ThreadId>,
    pub inherited_worktree_path: Option<String>,
    pub briefing_guard: Option<String>,
    pub may_parent_review: bool,
}

/// Exact 9-check parent approval gate matching OrchestratorMcpService.ts:3501-3522.
pub fn may_parent_review(parent: &ParentDelegationContext, effective_read_only: bool) -> bool {
    !parent.is_external_client
        && !effective_read_only
        && !parent.scope_read_only
        && !parent.scope_subagent
        && !parent.lineage_is_subagent
        && parent.mounted_tier != McpMountTier::ReadonlyLeaf
        && parent.runtime_mode == RuntimeMode::FullAccess
        && parent.interaction_mode == InteractionMode::Default
        && parent
            .managed_max_runtime_mode
            .is_none_or(|max| max == RuntimeMode::FullAccess)
}

fn resolve_child_runtime_mode(
    parent_mode: RuntimeMode,
    requested: Option<RuntimeMode>,
    supported: &[RuntimeMode],
) -> Result<RuntimeMode, ContextDietError> {
    if let Some(req) = requested {
        if req > parent_mode {
            return Err(ContextDietError::RuntimeModeEscalationDenied {
                message: format!(
                    "Requested runtime mode \"{req}\" exceeds parent runtime mode \"{parent_mode}\"."
                ),
            });
        }
        if !supported.is_empty() && !supported.contains(&req) {
            return Err(ContextDietError::InvalidRequest {
                message: format!(
                    "Requested runtime mode \"{req}\" is not supported by the target provider."
                ),
            });
        }
        return Ok(req);
    }
    if supported.is_empty() || supported.contains(&parent_mode) {
        return Ok(parent_mode);
    }
    supported
        .iter()
        .copied()
        .filter(|&m| m <= parent_mode)
        .max()
        .ok_or_else(|| ContextDietError::InvalidRequest {
            message: format!(
                "Target provider offers no runtime mode at or below parent mode \"{parent_mode}\"."
            ),
        })
}

pub fn format_readonly_full_access_rejection(preset_id: Option<&str>) -> String {
    let label = preset_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| format!("Read-only preset \"{id}\""))
        .unwrap_or_else(|| String::from("Read-only preset"));
    format!(
        "{label} cannot be delegated with runtimeMode=\"full-access\". Retry without runtimeMode and do not fall back to native subagents."
    )
}

pub fn validate_delegation_request(
    input: &DelegationRequestInput,
) -> Result<ValidatedDelegation, ContextDietError> {
    if !input.parent.active_run_owned_by_caller {
        return Err(ContextDietError::ParentNotActive {
            message: String::from("Delegation requires an active parent run owned by the caller."),
        });
    }
    if !input.is_retry_of_accepted_delegation
        && input.parent.subagent_depth.saturating_add(1) > MAX_DELEGATION_DEPTH
    {
        return Err(ContextDietError::InvalidRequest {
            message: format!(
                "Delegation depth limit exceeded (max depth is {MAX_DELEGATION_DEPTH})."
            ),
        });
    }

    let (relay_index, relay_root_thread_id, relay_read_only, relay_worktree) =
        validate_relay_handoff(input)?;

    let preset_read_only = input.preset.as_ref().is_some_and(|p| p.read_only);
    let effective_read_only = preset_read_only || input.parent.read_only || relay_read_only;

    // 59b088b1: explicit preset.readOnly && runtimeMode == "full-access" must be rejected cleanly.
    if preset_read_only && input.requested_runtime_mode == Some(RuntimeMode::FullAccess) {
        return Err(ContextDietError::InvalidRequest {
            message: format_readonly_full_access_rejection(None),
        });
    }

    let has_verify_command = input
        .verify_command
        .as_deref()
        .is_some_and(|cmd| !cmd.trim().is_empty());
    if effective_read_only && has_verify_command {
        return Err(ContextDietError::RuntimeModeEscalationDenied {
            message: String::from("Read-only delegated subagents cannot run verifyCommand."),
        });
    }

    let effective_runtime_mode = resolve_child_runtime_mode(
        input.parent.runtime_mode,
        input.requested_runtime_mode,
        &input.target_supported_runtime_modes,
    )?;

    let effective_interaction_mode = if effective_read_only {
        InteractionMode::Plan
    } else if let Some(req) = input.requested_interaction_mode {
        if req > input.parent.interaction_mode {
            return Err(ContextDietError::InteractionModeEscalationDenied {
                message: format!(
                    "Requested interaction mode \"{req}\" exceeds parent interaction mode \"{}\".",
                    input.parent.interaction_mode
                ),
            });
        }
        req
    } else {
        input.parent.interaction_mode
    };

    if has_verify_command {
        if effective_interaction_mode == InteractionMode::Plan {
            return Err(ContextDietError::InteractionModeEscalationDenied {
                message: String::from(
                    "Delegated subagents in \"plan\" interaction mode cannot run verifyCommand.",
                ),
            });
        }
        if matches!(
            effective_runtime_mode,
            RuntimeMode::ApprovalRequired | RuntimeMode::AutoAcceptEdits
        ) {
            return Err(ContextDietError::RuntimeModeEscalationDenied {
                message: format!(
                    "Delegated subagents with runtimeMode=\"{effective_runtime_mode}\" cannot run verifyCommand; requires \"auto\" or \"full-access\"."
                ),
            });
        }
    }

    let parent_review_allowed =
        !input.is_remote_target && may_parent_review(&input.parent, effective_read_only);
    let effective_approval_delegation =
        if parent_review_allowed && input.requested_approval_delegation == ApprovalDelegation::Parent
        {
            ApprovalDelegation::Parent
        } else {
            ApprovalDelegation::User
        };

    let effective_isolation = if effective_read_only {
        DelegationIsolation::Shared
    } else {
        input.requested_isolation
    };
    let inherited_worktree_path = if effective_read_only {
        None
    } else {
        relay_worktree
    };
    let briefing_guard = effective_read_only.then(|| READ_ONLY_SUBAGENT_BRIEFING_GUARD.to_owned());

    Ok(ValidatedDelegation {
        effective_read_only,
        effective_runtime_mode,
        effective_interaction_mode,
        effective_approval_delegation,
        effective_isolation,
        relay_index,
        relay_root_thread_id,
        inherited_worktree_path,
        briefing_guard,
        may_parent_review: parent_review_allowed,
    })
}

fn validate_relay_handoff(
    input: &DelegationRequestInput,
) -> Result<(u8, Option<ThreadId>, bool, Option<String>), ContextDietError> {
    let Some(source) = input.relay_source.as_ref() else {
        let idx = input.requested_relay_index.unwrap_or(0);
        if !(0..=i32::from(MAX_RELAY_INDEX)).contains(&idx) {
            return Err(ContextDietError::InvalidRequest {
                message: format!("relay_index must be an integer in 0..={MAX_RELAY_INDEX}."),
            });
        }
        return Ok((idx as u8, None, false, None));
    };

    if source.deleted {
        return Err(ContextDietError::InvalidRequest {
            message: String::from("continueFromThreadId references a deleted thread."),
        });
    }
    if source.project_id != input.parent.project_id {
        return Err(ContextDietError::InvalidRequest {
            message: String::from("continueFromThreadId must belong to the same project as parent."),
        });
    }
    if source.parent_thread_id.as_ref() != Some(&input.parent.thread_id) {
        return Err(ContextDietError::InvalidRequest {
            message: String::from("continueFromThreadId must be a direct child of the parent thread."),
        });
    }

    let expected_next = source.prior_relay_index.saturating_add(1);
    if expected_next > MAX_RELAY_INDEX {
        return Err(ContextDietError::InvalidRequest {
            message: format!(
                "Relay handoff limit exceeded: next relay_index {expected_next} exceeds {MAX_RELAY_INDEX}."
            ),
        });
    }
    let idx = match input.requested_relay_index {
        Some(req) => {
            if req < 0 || req > i32::from(MAX_RELAY_INDEX) || req as u8 != expected_next {
                return Err(ContextDietError::InvalidRequest {
                    message: format!(
                        "Monotonic relay_index violation: expected {expected_next}, got {req}."
                    ),
                });
            }
            req as u8
        }
        None => expected_next,
    };

    let relay_root = source
        .relay_root_thread_id
        .clone()
        .or_else(|| Some(source.thread_id.clone()));
    Ok((idx, relay_root, source.read_only, source.worktree_path.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_briefing_requires_text_even_after_denial() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut request = mk_input(RuntimeMode::Auto, InteractionMode::Default, None)?;
        assert!(
            validate_delegation_request(&request)?
                .briefing_guard
                .is_none()
        );
        request.parent.read_only = true;
        let guard = validate_delegation_request(&request)?
            .briefing_guard
            .ok_or("missing guard")?;
        for instruction in [
            "only built-in tools",
            "External MCP tools (mcp_*)",
            "are denied",
            "file is unreadable",
            "tool request is denied",
            "explain what you could not access",
            "final text answer",
            "Never leave the reply empty",
        ] {
            assert!(guard.contains(instruction), "{instruction}");
        }
        Ok(())
    }

    fn mk_input(
        runtime_mode: RuntimeMode,
        interaction_mode: InteractionMode,
        verify_command: Option<&str>,
    ) -> Result<DelegationRequestInput, Box<dyn std::error::Error>> {
        Ok(DelegationRequestInput {
            parent: ParentDelegationContext {
                thread_id: ThreadId::new("t_parent")?,
                project_id: ProjectId::new("p_1")?,
                active_run_owned_by_caller: true,
                subagent_depth: 0,
                runtime_mode,
                interaction_mode,
                read_only: false,
                is_external_client: false,
                scope_read_only: false,
                scope_subagent: false,
                lineage_is_subagent: false,
                mounted_tier: McpMountTier::SmartTiered,
                managed_max_runtime_mode: None,
            },
            preset: None,
            relay_source: None,
            requested_relay_index: None,
            requested_runtime_mode: None,
            requested_interaction_mode: None,
            target_supported_runtime_modes: vec![],
            requested_approval_delegation: ApprovalDelegation::User,
            requested_isolation: DelegationIsolation::Shared,
            mode: DelegationMode::Async,
            verify_command: verify_command.map(str::to_owned),
            is_remote_target: false,
            is_retry_of_accepted_delegation: false,
        })
    }

    #[test]
    fn verify_command_blocked_in_plan_approval_required_and_auto_accept_edits()
    -> Result<(), Box<dyn std::error::Error>> {
        assert!(format_readonly_full_access_rejection(Some("scout")).contains("\"scout\""));
        assert!(matches!(
            validate_delegation_request(&mk_input(RuntimeMode::FullAccess, InteractionMode::Plan, Some("cargo test"))?),
            Err(ContextDietError::InteractionModeEscalationDenied { .. })
        ));
        assert!(matches!(
            validate_delegation_request(&mk_input(RuntimeMode::ApprovalRequired, InteractionMode::Default, Some("cargo test"))?),
            Err(ContextDietError::RuntimeModeEscalationDenied { .. })
        ));
        assert!(matches!(
            validate_delegation_request(&mk_input(RuntimeMode::AutoAcceptEdits, InteractionMode::Default, Some("cargo test"))?),
            Err(ContextDietError::RuntimeModeEscalationDenied { .. })
        ));
        assert!(validate_delegation_request(&mk_input(RuntimeMode::Auto, InteractionMode::Default, Some("cargo test"))?).is_ok());
        Ok(())
    }
}
