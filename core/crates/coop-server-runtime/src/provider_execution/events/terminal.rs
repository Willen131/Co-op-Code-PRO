//! Turn-wide accounting is independent of preset budgets and provider protocols.
use super::{ExecResult, ToolStatus, Turn};
use crate::provider_execution::exec_error::ProviderExecError;

const DENIAL_LIMIT: usize = 6;
const SAME_TOOL_LIMIT: usize = 3;

#[derive(Default)]
pub(super) struct ToolOutcomes {
    acp_instance_home: Option<std::path::PathBuf>,
    succeeded: u32,
    failed: u32,
    cancelled: u32,
    policy_denied: u32,
    signatures: [u64; DENIAL_LIMIT],
    streak: usize,
    tripped: bool,
}

impl ToolOutcomes {
    pub(super) fn record(&mut self, status: ToolStatus) {
        // Activities retire a key exactly once and cap the number of keys per turn.
        match status {
            ToolStatus::Completed => {
                self.succeeded += 1;
                self.streak = 0;
            }
            ToolStatus::Failed => self.failed += 1,
            ToolStatus::Cancelled | ToolStatus::Interrupted => self.cancelled += 1,
            ToolStatus::Running => {}
        }
    }

    fn deny(&mut self, signature: u64) {
        if self.tripped {
            return;
        }
        self.policy_denied = self.policy_denied.saturating_add(1);
        self.signatures[self.streak] = signature;
        self.streak += 1;
        self.tripped = self.streak == DENIAL_LIMIT
            || self.signatures[..self.streak]
                .iter()
                .filter(|&&id| id == signature)
                .count()
                >= SAME_TOOL_LIMIT;
    }

    fn counts(&self) -> String {
        format!(
            "succeeded={}, failed={}, cancelled={}, policy_denied={}",
            self.succeeded, self.failed, self.cancelled, self.policy_denied
        )
    }
}

impl Turn<'_> {
    // Populated at ACP launch from the same instance snapshot as the executable.
    pub(in crate::provider_execution) fn acp_instance_home(
        &mut self,
    ) -> &mut Option<std::path::PathBuf> {
        &mut self.tools.acp_instance_home
    }

    fn has_assistant_output(&self) -> bool {
        // Check the current body: a late snapshot may retract a previous
        // answer. Only unflushed or retracted messages need a final scan.
        self.assistant_output
            .and_then(|index| self.messages.get(index))
            .is_some_and(|(_, text)| !text.trim_start().is_empty())
            || self
                .messages
                .iter()
                .any(|(_, text)| !text.trim_start().is_empty())
    }

    pub(in crate::provider_execution) fn record_policy_denial(&mut self, signature: u64) {
        self.tools.deny(signature);
    }

    pub(in crate::provider_execution) fn had_policy_denial(&self) -> bool {
        self.tools.policy_denied > 0
    }

    pub(in crate::provider_execution) fn reset_policy_denials(&mut self) {
        self.tools.streak = 0;
    }

    // Check after sending the denial so even the last request receives its response.
    pub(in crate::provider_execution) fn check_policy_denials(&self) -> ExecResult {
        if *self.job.cancel.borrow() || self.ctx.is_cancelled() {
            return Err(ProviderExecError::Interrupted);
        }
        if self.tools.tripped {
            return Err(ProviderExecError::failed(format!(
                "Repeated tool requests denied by policy ({})",
                self.tools.counts()
            )));
        }
        Ok(())
    }

    pub(in crate::provider_execution) fn terminal_result(
        &mut self,
        result: ExecResult,
    ) -> ExecResult {
        if self.tools.tripped {
            // Keep a provider's stderr and prior failure metadata out of this diagnostic.
            self.failure = None;
        }
        self.check_policy_denials()?;
        result?;
        self.compaction.confirm(self.job)?;
        if self.requested_compaction()
            || self.compaction.completed
            || self.nonempty_proposals != 0
            || self.has_assistant_output()
        {
            return Ok(());
        }

        // MCP can replace a native checklist without touching Turn.plans. Use the
        // run-indexed projection only on the empty-output path.
        let unfinished: bool = self
            .sink
            .kernel()
            .read(|db| {
                Ok(db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_plans
                 WHERE thread_id=?1 AND run_id=?2 AND kind='todo_list' AND status='active')",
                    (&self.job.thread, self.job.run["id"].as_str()),
                    |row| row.get(0),
                )?)
            })
            .map_err(|_| "Cannot determine provider checklist status")?;
        let delegated = self.job.run["delegatedTaskId"]
            .as_str()
            .is_some_and(|id| !id.trim().is_empty());
        if self.tools.failed > 0
            || self.tools.cancelled > 0
            || self.had_policy_denial()
            || unfinished
            || delegated
        {
            self.failure = None;
            return Err(ProviderExecError::failed(format!(
                "Provider returned no assistant output or proposed plan ({}, unfinished_todo={unfinished}, delegated={delegated})",
                self.tools.counts()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
