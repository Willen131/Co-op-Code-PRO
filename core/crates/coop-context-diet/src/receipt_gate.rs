//! Bound retry decisions and report unmet settlement requirements
//! 512-entry LRU; hard steer bounce circuit breaker (MAX_TOTAL_STEER_BOUNCES); degraded finalization with structured unmet_requirements; [Verified Receipt] <= 220 chars

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::Arc,
    time::Duration,
};

use coop_primitives::ThreadId;
use coop_vcs::VcsEngine;
use parking_lot::Mutex;
#[path = "receipt_types.rs"]
mod types;
pub use types::*;
#[path = "receipt_verify.rs"]
mod verify;
use verify::run_verify_command_with_timeout;

use crate::output_diet::{FoldToolOutputInput, fold_tool_output};
use crate::output_diet_store::{OutputDietStore, StoreAndFoldInput};
use crate::receipt_gate_vcs::summarize_exported_symbols;
pub use crate::receipt_gate_vcs::{
    capture_workspace_baseline_snapshot, compute_net_workspace_changes, find_out_of_scope_files,
    format_verified_receipt_text, glob_pattern_to_regex,
};

pub const MAX_GATE_ENTRIES: usize = 512;
pub const MAX_RECEIPT_TEXT_CHARS: usize = 220;
pub const MAX_SCOPE_BOUNCES: u8 = 1;
pub const MAX_VERIFY_BOUNCES: u8 = 1;
pub const MAX_TOTAL_STEER_BOUNCES: u8 = MAX_SCOPE_BOUNCES + MAX_VERIFY_BOUNCES;
pub const VERIFY_COMMAND_TIMEOUT_SECS: u64 = 120;
const MAX_VERIFY_STEER_OUTPUT_CHARS: usize = 1_500;
const MAX_UNMET_SNIPPET_CHARS: usize = 320;

struct LruMap<K, V> {
    max_entries: usize,
    order: VecDeque<K>,
    entries: HashMap<K, V>,
}

impl<K: Eq + std::hash::Hash + Clone, V> LruMap<K, V> {
    fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            order: VecDeque::new(),
            entries: HashMap::new(),
        }
    }

    fn promote(&mut self, key: &K) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
    }

    fn insert(&mut self, key: K, value: V) {
        self.promote(&key);
        self.entries.insert(key, value);
        while self.entries.len() > self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        if self.entries.contains_key(key) {
            self.promote(key);
        }
        self.entries.get(key)
    }

    fn remove(&mut self, key: &K) {
        if self.entries.remove(key).is_some()
            && let Some(pos) = self.order.iter().position(|k| k == key)
        {
            self.order.remove(pos);
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct RetryCounts {
    scope: u8,
    verify: u8,
    total: u8,
}

struct GateState {
    configs: LruMap<ThreadId, SubagentGateConfig>,
    baselines: LruMap<ThreadId, WorkspaceBaselineSnapshot>,
    receipts: LruMap<ThreadId, SubagentVerifiedReceipt>,
    retries: LruMap<ThreadId, RetryCounts>,
}

pub struct SubagentReceiptGate {
    vcs: VcsEngine,
    diet_store: Option<Arc<OutputDietStore>>,
    max_total_bounces: u8,
    state: Mutex<GateState>,
}

impl Default for SubagentReceiptGate {
    fn default() -> Self {
        Self::new(VcsEngine::new(), None, MAX_GATE_ENTRIES)
    }
}

impl SubagentReceiptGate {
    pub fn new(
        vcs: VcsEngine,
        diet_store: Option<Arc<OutputDietStore>>,
        max_entries: usize,
    ) -> Self {
        let cap = max_entries.max(1);
        Self {
            vcs,
            diet_store,
            max_total_bounces: MAX_TOTAL_STEER_BOUNCES,
            state: Mutex::new(GateState {
                configs: LruMap::new(cap),
                baselines: LruMap::new(cap),
                receipts: LruMap::new(cap),
                retries: LruMap::new(cap),
            }),
        }
    }

    pub fn with_max_steer_bounces(mut self, max_total_bounces: u8) -> Self {
        self.max_total_bounces = max_total_bounces.min(MAX_TOTAL_STEER_BOUNCES);
        self
    }

    fn try_consume_bounce(&self, thread_id: &ThreadId, reason: SteerReason) -> bool {
        let mut st = self.state.lock();
        // Never evict an active budget to make room for another child.
        if st.receipts.entries.contains_key(thread_id)
            || (!st.retries.entries.contains_key(thread_id)
                && st.retries.entries.len() >= st.retries.max_entries)
        {
            return false;
        }
        let mut cur = st.retries.get(thread_id).copied().unwrap_or_default();
        if cur.total >= self.max_total_bounces {
            return false;
        }
        let slot = match reason {
            SteerReason::ScopeViolation if cur.scope < MAX_SCOPE_BOUNCES => &mut cur.scope,
            SteerReason::VerifyFailed if cur.verify < MAX_VERIFY_BOUNCES => &mut cur.verify,
            _ => return false,
        };
        *slot = slot.saturating_add(1);
        cur.total = cur.total.saturating_add(1);
        st.retries.insert(thread_id.clone(), cur);
        true
    }

    pub fn register_gate_config(&self, thread_id: ThreadId, config: SubagentGateConfig) {
        let mut st = self.state.lock();
        // Retrying the same registration must not replenish a child's budget.
        if st.configs.get(&thread_id) == Some(&config) {
            return;
        }
        st.receipts.remove(&thread_id);
        st.configs.insert(thread_id, config);
    }

    pub fn register_workspace_baseline(
        &self,
        thread_id: ThreadId,
        baseline: WorkspaceBaselineSnapshot,
    ) {
        self.state.lock().baselines.insert(thread_id, baseline);
    }

    /// Only explicit in-memory registrations can trigger automatic settlement.
    /// Verification commands require a separate host decision and never come from an effect.
    pub fn registered_scope_settlement(&self, child_thread_id: ThreadId) -> Option<EvaluateSettlementInput> {
        let mut state = self.state.lock();
        if state.receipts.entries.contains_key(&child_thread_id) {
            return None;
        }
        let config = state.configs.get(&child_thread_id)?.clone();
        if config.verify_command.is_some() {
            return None;
        }
        let baseline = state.baselines.get(&child_thread_id).cloned();
        if !config.allowed_paths.is_empty() && (baseline.is_none() || config.workspace_root.is_none()) {
            return None;
        }
        Some(EvaluateSettlementInput {
            child_thread_id,
            workspace_root: None,
            config: Some(config),
            baseline,
            net_changes_override: None,
            verify_output_override: None,
        })
    }

    pub fn get_verified_receipt(&self, thread_id: &ThreadId) -> Option<SubagentVerifiedReceipt> {
        self.state.lock().receipts.get(thread_id).cloned()
    }

    pub fn clear_gate_state(&self, thread_id: &ThreadId) {
        let mut st = self.state.lock();
        st.configs.remove(thread_id);
        st.baselines.remove(thread_id);
        st.receipts.remove(thread_id);
        st.retries.remove(thread_id);
    }

    pub async fn evaluate_on_settlement(
        &self,
        input: EvaluateSettlementInput,
    ) -> SubagentReceiptGateOutcome {
        self.evaluate(input, true).await
    }

    /// A completed provider turn cannot consume a steer. Record unmet checks in its receipt.
    pub async fn evaluate_after_completion(
        &self,
        input: EvaluateSettlementInput,
    ) -> SubagentReceiptGateOutcome {
        self.evaluate(input, false).await
    }

    async fn evaluate(
        &self,
        input: EvaluateSettlementInput,
        can_steer: bool,
    ) -> SubagentReceiptGateOutcome {
        let (config, saved_baseline) = {
            let mut st = self.state.lock();
            let cfg = input
                .config
                .clone()
                .or_else(|| st.configs.get(&input.child_thread_id).cloned())
                .unwrap_or_default();
            let base = input
                .baseline
                .clone()
                .or_else(|| st.baselines.get(&input.child_thread_id).cloned());
            (cfg, base)
        };
        let workspace_root = input.workspace_root.or(config.workspace_root.clone());

        let net = if let Some(override_net) = input.net_changes_override {
            override_net
        } else if let Some(root) = workspace_root.as_deref() {
            let baseline = match saved_baseline {
                Some(b) => Some(b),
                None => capture_workspace_baseline_snapshot(&self.vcs, root)
                    .await
                    .ok(),
            };
            match baseline {
                Some(b) => compute_net_workspace_changes(&self.vcs, &b, root)
                    .await
                    .unwrap_or_default(),
                None => NetWorkspaceChanges::default(),
            }
        } else {
            NetWorkspaceChanges::default()
        };

        let out_of_scope = find_out_of_scope_files(&net.all_changed, &config.allowed_paths);
        if can_steer && !out_of_scope.is_empty()
            && self.try_consume_bounce(&input.child_thread_id, SteerReason::ScopeViolation)
        {
            return SubagentReceiptGateOutcome::Steer {
                reason: SteerReason::ScopeViolation,
                steer_message: format!(
                    "[SCOPE_VIOLATION] Modified files outside allowedPaths: {}. Revert those out-of-scope edits and keep changes strictly within: {}.",
                    out_of_scope.join(", "),
                    config.allowed_paths.join(", ")
                ),
            };
        }

        let mut verify_unmet = None;
        let (verify_status, verify_exit_code, verify_duration_ms) = if let Some(cmd) = config
            .verify_command
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let cmd_result = if let Some(override_out) = input.verify_output_override {
                override_out
            } else if let Some(root) = workspace_root.as_deref() {
                run_verify_command_with_timeout(
                    cmd,
                    root,
                    Duration::from_secs(VERIFY_COMMAND_TIMEOUT_SECS),
                )
                .await
            } else {
                VerifyCommandOutput {
                    exit_code: 1,
                    timed_out: false,
                    duration_ms: 0,
                    raw_output: String::from("verify error: missing workspace root"),
                }
            };
            let ws_str = workspace_root.as_deref().and_then(Path::to_str);
            let folded_text =
                self.fold_verify_output(&input.child_thread_id, cmd, &cmd_result, ws_str);
            if can_steer && cmd_result.exit_code != 0
                && self.try_consume_bounce(&input.child_thread_id, SteerReason::VerifyFailed)
            {
                let snippet: String = folded_text
                    .chars()
                    .take(MAX_VERIFY_STEER_OUTPUT_CHARS)
                    .collect();
                return SubagentReceiptGateOutcome::Steer {
                    reason: SteerReason::VerifyFailed,
                    steer_message: format!(
                        "[VERIFY_FAILED] Command \"{cmd}\" exited with code {}. Fix the errors below and finish cleanly:\n{snippet}",
                        cmd_result.exit_code
                    ),
                };
            }
            if cmd_result.exit_code == 0 {
                (VerifyStatus::Passed, Some(0), Some(cmd_result.duration_ms))
            } else {
                verify_unmet = Some(build_verify_unmet(cmd, &cmd_result, &folded_text));
                (
                    VerifyStatus::Failed,
                    Some(cmd_result.exit_code),
                    Some(cmd_result.duration_ms),
                )
            }
        } else {
            (VerifyStatus::Skipped, None, None)
        };

        let savings = self
            .diet_store
            .as_ref()
            .map(|s| s.get_thread_savings(&input.child_thread_id))
            .unwrap_or_default();
        let scope_status = if config.allowed_paths.is_empty() {
            ScopeStatus::Unchecked
        } else if !out_of_scope.is_empty() {
            ScopeStatus::Violation
        } else {
            ScopeStatus::Clean
        };
        let mut unmet_requirements = Vec::new();
        if !out_of_scope.is_empty() {
            unmet_requirements.push(UnmetRequirement {
                kind: UnmetRequirementKind::ScopeViolation,
                summary: format!(
                    "{} file(s) modified outside allowedPaths",
                    out_of_scope.len()
                ),
                paths: out_of_scope.clone(),
                command: None,
                exit_code: None,
                output_snippet: None,
            });
        }
        if let Some(item) = verify_unmet {
            unmet_requirements.push(item);
        }
        let steer_bounces_used = self
            .state
            .lock()
            .retries
            .get(&input.child_thread_id)
            .map_or(0, |r| r.total);
        let degraded_finalization = !unmet_requirements.is_empty();
        let exported_symbol_summary = workspace_root
            .as_deref()
            .and_then(|root| summarize_exported_symbols(root, &net.all_changed));

        let mut receipt = SubagentVerifiedReceipt {
            changed_file_count: net.all_changed.len(),
            insertions: net.insertions,
            deletions: net.deletions,
            scope_status,
            out_of_scope_files: out_of_scope,
            verify_status,
            verify_exit_code,
            verify_duration_ms,
            folded_saved_chars: savings.saved_chars,
            folded_estimated_tokens_saved: savings.estimated_tokens_saved,
            exported_symbol_summary,
            receipt_text: String::new(),
            degraded_finalization,
            steer_bounces_used,
            unmet_requirements,
        };
        let base_text = format_verified_receipt_text(&receipt);
        receipt.receipt_text = if degraded_finalization {
            append_degraded_tag(base_text, steer_bounces_used, self.max_total_bounces)
        } else {
            base_text
        };
        self.state
            .lock()
            .receipts
            .insert(input.child_thread_id, receipt.clone());
        SubagentReceiptGateOutcome::Finalize { receipt }
    }

    fn fold_verify_output(
        &self,
        tid: &ThreadId,
        cmd: &str,
        res: &VerifyCommandOutput,
        ws: Option<&str>,
    ) -> String {
        match self.diet_store.as_ref() {
            Some(store) => {
                store
                    .store_and_fold(&StoreAndFoldInput {
                        thread_id: tid.clone(),
                        text: &res.raw_output,
                        tool_name: Some("verify_command"),
                        command: Some(cmd),
                        exit_code: Some(res.exit_code),
                        workspace_root: ws,
                        threshold_chars: None,
                    })
                    .result
                    .text
            }
            None => {
                fold_tool_output(&FoldToolOutputInput {
                    text: &res.raw_output,
                    tool_name: Some("verify_command"),
                    command: Some(cmd),
                    exit_code: Some(res.exit_code),
                    workspace_root: ws,
                    threshold_chars: None,
                    ref_id: None,
                })
                .text
            }
        }
    }
}

fn build_verify_unmet(cmd: &str, res: &VerifyCommandOutput, folded: &str) -> UnmetRequirement {
    let trimmed = folded.trim();
    let output_snippet =
        (!trimmed.is_empty()).then(|| trimmed.chars().take(MAX_UNMET_SNIPPET_CHARS).collect());
    let (kind, summary) = if res.timed_out {
        (
            UnmetRequirementKind::VerifyTimedOut,
            format!("verify command \"{cmd}\" timed out"),
        )
    } else {
        (
            UnmetRequirementKind::VerifyFailed,
            format!(
                "verify command \"{cmd}\" exited with code {}",
                res.exit_code
            ),
        )
    };
    UnmetRequirement {
        kind,
        summary,
        paths: Vec::new(),
        command: Some(cmd.to_owned()),
        exit_code: Some(res.exit_code),
        output_snippet,
    }
}

fn append_degraded_tag(base: String, used: u8, cap: u8) -> String {
    let tag = format!(" | degraded({used}/{cap})");
    if base.chars().count() + tag.chars().count() <= MAX_RECEIPT_TEXT_CHARS {
        return format!("{base}{tag}");
    }
    let keep = MAX_RECEIPT_TEXT_CHARS.saturating_sub(tag.chars().count() + 3);
    let head: String = base.chars().take(keep).collect();
    format!("{}...{tag}", head.trim_end())
}

#[cfg(test)]
#[path = "receipt_gate_tests.rs"]
mod tests;
