//! @layer L2
//! @purpose Production-active SubagentReceiptGate enforcing allowedPaths scope, verifyCommand and verified receipts
//! @invariants 512-entry LRU; max 1 scope_violation + max 1 verify_failed bounce; [Verified Receipt] <= 220 chars
//! @public-surface MAX_GATE_ENTRIES, MAX_RECEIPT_TEXT_CHARS, SubagentGateConfig, WorkspaceBaselineSnapshot, NetWorkspaceChanges, VerifyCommandOutput, ScopeStatus, VerifyStatus, SteerReason, SubagentVerifiedReceipt, SubagentReceiptGateOutcome, EvaluateSettlementInput, SubagentReceiptGate, find_out_of_scope_files, format_verified_receipt_text, capture_workspace_baseline_snapshot, compute_net_workspace_changes

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use coop_primitives::ThreadId;
use coop_vcs::{BaselineFileEntry, VcsEngine};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt as _;

use crate::output_diet::{FoldToolOutputInput, fold_tool_output};
use crate::output_diet_store::{OutputDietStore, StoreAndFoldInput};
pub use crate::receipt_gate_vcs::{
    capture_workspace_baseline_snapshot, compute_net_workspace_changes, find_out_of_scope_files,
    format_verified_receipt_text, glob_pattern_to_regex,
};
use crate::receipt_gate_vcs::summarize_exported_symbols;

pub const MAX_GATE_ENTRIES: usize = 512;
pub const MAX_RECEIPT_TEXT_CHARS: usize = 220;
pub const MAX_SCOPE_BOUNCES: u8 = 1;
pub const MAX_VERIFY_BOUNCES: u8 = 1;
pub const VERIFY_COMMAND_TIMEOUT_SECS: u64 = 120;
const MAX_VERIFY_STEER_OUTPUT_CHARS: usize = 1_500;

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

    fn insert(&mut self, key: K, value: V) {
        if self.entries.contains_key(&key)
            && let Some(pos) = self.order.iter().position(|k| k == &key)
        {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
        while self.entries.len() > self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            }
        }
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        if self.entries.contains_key(key) {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.clone());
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
            state: Mutex::new(GateState {
                configs: LruMap::new(cap),
                baselines: LruMap::new(cap),
                receipts: LruMap::new(cap),
                retries: LruMap::new(cap),
            }),
        }
    }

    pub fn register_gate_config(&self, thread_id: ThreadId, config: SubagentGateConfig) {
        let mut st = self.state.lock();
        st.retries.remove(&thread_id);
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
        let (config, saved_baseline, retries) = {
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
            let retry = st
                .retries
                .get(&input.child_thread_id)
                .copied()
                .unwrap_or_default();
            (cfg, base, retry)
        };
        let workspace_root = input.workspace_root.or(config.workspace_root.clone());

        let net = if let Some(override_net) = input.net_changes_override {
            override_net
        } else if let Some(root) = workspace_root.as_deref() {
            let baseline = match saved_baseline {
                Some(b) => Some(b),
                None => capture_workspace_baseline_snapshot(&self.vcs, root).await.ok(),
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
        if !out_of_scope.is_empty() && retries.scope < MAX_SCOPE_BOUNCES {
            self.state.lock().retries.insert(
                input.child_thread_id.clone(),
                RetryCounts {
                    scope: retries.scope + 1,
                    verify: retries.verify,
                },
            );
            return SubagentReceiptGateOutcome::Steer {
                reason: SteerReason::ScopeViolation,
                steer_message: format!(
                    "[SCOPE_VIOLATION] Modified files outside allowedPaths: {}. Revert those out-of-scope edits and keep changes strictly within: {}.",
                    out_of_scope.join(", "),
                    config.allowed_paths.join(", ")
                ),
            };
        }

        let (verify_status, verify_exit_code, verify_duration_ms) =
            if let Some(cmd) = config.verify_command.as_deref().filter(|s| !s.trim().is_empty()) {
                let cmd_result = if let Some(override_out) = input.verify_output_override {
                    override_out
                } else if let Some(root) = workspace_root.as_deref() {
                    run_verify_command(cmd, root).await
                } else {
                    VerifyCommandOutput {
                        exit_code: 1,
                        timed_out: false,
                        duration_ms: 0,
                        raw_output: String::from("verify error: missing workspace root"),
                    }
                };
                let ws_str = workspace_root.as_deref().and_then(Path::to_str);
                let folded_text = match self.diet_store.as_ref() {
                    Some(store) => store
                        .store_and_fold(&StoreAndFoldInput {
                            thread_id: input.child_thread_id.clone(),
                            text: &cmd_result.raw_output,
                            tool_name: Some("verify_command"),
                            command: Some(cmd),
                            exit_code: Some(cmd_result.exit_code),
                            workspace_root: ws_str,
                            threshold_chars: None,
                        })
                        .result
                        .text,
                    None => fold_tool_output(&FoldToolOutputInput {
                        text: &cmd_result.raw_output,
                        tool_name: Some("verify_command"),
                        command: Some(cmd),
                        exit_code: Some(cmd_result.exit_code),
                        workspace_root: ws_str,
                        threshold_chars: None,
                        ref_id: None,
                    })
                    .text,
                };
                if cmd_result.exit_code != 0 && retries.verify < MAX_VERIFY_BOUNCES {
                    self.state.lock().retries.insert(
                        input.child_thread_id.clone(),
                        RetryCounts {
                            scope: retries.scope,
                            verify: retries.verify + 1,
                        },
                    );
                    let snippet: String =
                        folded_text.chars().take(MAX_VERIFY_STEER_OUTPUT_CHARS).collect();
                    return SubagentReceiptGateOutcome::Steer {
                        reason: SteerReason::VerifyFailed,
                        steer_message: format!(
                            "[VERIFY_FAILED] Command \"{cmd}\" exited with code {}. Fix the errors below and finish cleanly:\n{snippet}",
                            cmd_result.exit_code
                        ),
                    };
                }
                let status = if cmd_result.exit_code == 0 {
                    VerifyStatus::Passed
                } else {
                    VerifyStatus::Failed
                };
                (status, Some(cmd_result.exit_code), Some(cmd_result.duration_ms))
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
        };
        receipt.receipt_text = format_verified_receipt_text(&receipt);
        self.state
            .lock()
            .receipts
            .insert(input.child_thread_id, receipt.clone());
        SubagentReceiptGateOutcome::Finalize { receipt }
    }
}

async fn run_verify_command(command: &str, cwd: &Path) -> VerifyCommandOutput {
    run_verify_command_with_timeout(
        command,
        cwd,
        Duration::from_secs(VERIFY_COMMAND_TIMEOUT_SECS),
    )
    .await
}

async fn run_verify_command_with_timeout(
    command: &str,
    cwd: &Path,
    timeout: Duration,
) -> VerifyCommandOutput {
    let started = Instant::now();
    #[cfg(windows)]
    let mut cmd = {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/C", command]).creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("sh");
        c.args(["-lc", command]);
        c
    };
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return VerifyCommandOutput {
                exit_code: 1,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
                raw_output: format!("verify error: {err}"),
            };
        }
    };
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout_pipe {
            let _ = out.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr_pipe {
            let _ = err.read_to_end(&mut buf).await;
        }
        buf
    });

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout = stdout_task.await.unwrap_or_default();
            let stderr = stderr_task.await.unwrap_or_default();
            let mut raw = String::from_utf8_lossy(&stdout).into_owned();
            if !stderr.is_empty() {
                if !raw.is_empty() && !raw.ends_with('\n') {
                    raw.push('\n');
                }
                raw.push_str(&String::from_utf8_lossy(&stderr));
            }
            VerifyCommandOutput {
                exit_code: status.code().unwrap_or(1),
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
                raw_output: raw,
            }
        }
        Ok(Err(err)) => {
            stdout_task.abort();
            stderr_task.abort();
            VerifyCommandOutput {
                exit_code: 1,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as u64,
                raw_output: format!("verify error: {err}"),
            }
        }
        Err(_) => {
            let _ = child.kill().await;
            stdout_task.abort();
            stderr_task.abort();
            VerifyCommandOutput {
                exit_code: 124,
                timed_out: true,
                duration_ms: started.elapsed().as_millis() as u64,
                raw_output: format!("verify command timed out after {}ms", timeout.as_millis()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn run_verify_command_times_out_and_kills_child() {
        #[cfg(windows)]
        let slow_cmd = "ping -n 6 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let slow_cmd = "sleep 5";
        let out = run_verify_command_with_timeout(
            slow_cmd,
            &std::env::temp_dir(),
            Duration::from_millis(120),
        )
        .await;
        assert!(out.timed_out);
        assert_eq!(out.exit_code, 124);
    }

    #[test]
    fn lru_map_get_promotes_entry_and_evicts_least_recently_used() {
        let mut map = LruMap::new(2);
        map.insert("a", 1);
        map.insert("b", 2);
        assert_eq!(map.get(&"a"), Some(&1));
        map.insert("c", 3);
        assert_eq!(map.get(&"a"), Some(&1));
        assert_eq!(map.get(&"b"), None);
        assert_eq!(map.get(&"c"), Some(&3));
    }
}
