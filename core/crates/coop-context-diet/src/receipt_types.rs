//! Inputs, retry reasons and the structured result of a child settlement.
use coop_primitives::ThreadId;
use coop_vcs::BaselineFileEntry;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentGateConfig {
    pub allowed_paths: Vec<String>,
    pub verify_command: Option<String>,
    pub workspace_root: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceBaselineSnapshot {
    pub head_oid: Option<String>,
    pub files: BTreeMap<String, BaselineFileEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetWorkspaceChanges {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
    pub all_changed: Vec<String>,
    pub insertions: u64,
    pub deletions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyCommandOutput {
    pub exit_code: i32,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub raw_output: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeStatus {
    Unchecked,
    Clean,
    Violation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyStatus {
    Skipped,
    Passed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerReason {
    ScopeViolation,
    VerifyFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnmetRequirementKind {
    ScopeViolation,
    VerifyFailed,
    VerifyTimedOut,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmetRequirement {
    pub kind: UnmetRequirementKind,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_snippet: Option<String>,
}

fn is_false(v: &bool) -> bool {
    !*v
}
fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentVerifiedReceipt {
    pub changed_file_count: usize,
    pub insertions: u64,
    pub deletions: u64,
    pub scope_status: ScopeStatus,
    pub out_of_scope_files: Vec<String>,
    pub verify_status: VerifyStatus,
    pub verify_exit_code: Option<i32>,
    pub verify_duration_ms: Option<u64>,
    pub folded_saved_chars: usize,
    pub folded_estimated_tokens_saved: usize,
    pub exported_symbol_summary: Option<String>,
    pub receipt_text: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub degraded_finalization: bool,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub steer_bounces_used: u8,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmet_requirements: Vec<UnmetRequirement>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SubagentReceiptGateOutcome {
    Steer {
        reason: SteerReason,
        steer_message: String,
    },
    Finalize {
        receipt: SubagentVerifiedReceipt,
    },
}

#[derive(Debug, Clone)]
pub struct EvaluateSettlementInput {
    pub child_thread_id: ThreadId,
    pub workspace_root: Option<PathBuf>,
    pub baseline: Option<WorkspaceBaselineSnapshot>,
    pub config: Option<SubagentGateConfig>,
    pub net_changes_override: Option<NetWorkspaceChanges>,
    pub verify_output_override: Option<VerifyCommandOutput>,
}
