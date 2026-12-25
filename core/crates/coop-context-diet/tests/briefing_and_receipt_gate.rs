use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use coop_context_diet::{
    BriefingPackBuilder, BuildBriefingContextInput, ContextDietError, EvaluateSettlementInput,
    MAX_RECEIPT_TEXT_CHARS, NetWorkspaceChanges, OutputDietStore, ScopeStatus, SteerReason,
    SubagentGateConfig, SubagentReceiptGate, SubagentReceiptGateOutcome, VerifyCommandOutput,
    VerifyStatus, find_out_of_scope_files,
};
use coop_primitives::ThreadId;
use coop_vcs::VcsEngine;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create(prefix: &str) -> Result<Self, std::io::Error> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{nanos}", std::process::id()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn briefing_pack_extracts_symbols_one_hop_contracts_and_blocks_escapes() -> TestResult {
    let dir = TempDirGuard::create("coop_briefing")?;
    let src = dir.0.join("src");
    fs::create_dir_all(&src)?;
    fs::write(
        src.join("contracts.ts"),
        "export interface DietPlan {\n  budget: number;\n}\nexport type DietMode = \"strict\" | \"relaxed\";\nexport function helperFn() { return 1; }\n",
    )?;
    fs::write(
        src.join("service.ts"),
        "import type { DietPlan } from \"./contracts\";\nexport class DietService {\n  async evaluate(plan: DietPlan): Promise<void> {\n    return;\n  }\n}\nexport const runDiet = () => {\n  return true;\n};\n",
    )?;

    let pack = BriefingPackBuilder::build(&BuildBriefingContextInput {
        workspace_root: dir.0.clone(),
        focus_files: vec![String::from("src/service.ts")],
        allowed_paths: vec![String::from("src/**")],
        max_chars: None,
    })?;
    assert!(pack.text.starts_with("<briefing_context>"));
    assert!(pack.text.ends_with("</briefing_context>"));
    assert_eq!(pack.included_files, vec!["src/service.ts"]);
    assert_eq!(pack.one_hop_files, vec!["src/contracts.ts"]);
    assert!(pack.text.contains("export class DietService"));
    assert!(pack.text.contains("async evaluate(plan: DietPlan)"));
    assert!(pack.text.contains("### src/contracts.ts (referenced contract)"));
    assert!(pack.text.contains("export interface DietPlan"));
    // Non-contract function must be filtered out of 1-hop contract block.
    assert!(!pack.text.contains("export function helperFn"));

    let escaped = BriefingPackBuilder::build(&BuildBriefingContextInput {
        workspace_root: dir.0.clone(),
        focus_files: vec![String::from("../outside.ts")],
        allowed_paths: vec![],
        max_chars: None,
    });
    assert!(matches!(escaped, Err(ContextDietError::WorkspaceEscape { .. })));

    let abs_err = BriefingPackBuilder::build(&BuildBriefingContextInput {
        workspace_root: dir.0.clone(),
        focus_files: vec![String::from("/etc/passwd")],
        allowed_paths: vec![],
        max_chars: None,
    });
    assert!(matches!(abs_err, Err(ContextDietError::WorkspaceEscape { .. })));
    Ok(())
}

#[tokio::test]
async fn receipt_gate_enforces_single_scope_and_verify_bounces_then_finalizes() -> TestResult {
    let dir = TempDirGuard::create("coop_receipt")?;
    let src = dir.0.join("src");
    fs::create_dir_all(&src)?;
    fs::write(
        src.join("widget.ts"),
        "export function renderWidget() { return 1; }\nexport interface WidgetProps { id: string }\n",
    )?;

    let out_of_scope = find_out_of_scope_files(
        &[String::from("src/widget.ts"), String::from("Cargo.toml")],
        &[String::from("src/**")],
    );
    assert_eq!(out_of_scope, vec!["Cargo.toml"]);

    let diet = Arc::new(OutputDietStore::default());
    let gate = SubagentReceiptGate::new(VcsEngine::new(), Some(diet), 4);
    let child_id = ThreadId::new("thread_sub_1")?;

    gate.register_gate_config(
        child_id.clone(),
        SubagentGateConfig {
            allowed_paths: vec![String::from("src/**")],
            verify_command: Some(String::from("cargo test")),
            workspace_root: Some(dir.0.clone()),
        },
    );

    // Bounce 1: scope violation -> steer
    let first = gate
        .evaluate_on_settlement(EvaluateSettlementInput {
            child_thread_id: child_id.clone(),
            workspace_root: Some(dir.0.clone()),
            baseline: None,
            config: None,
            net_changes_override: Some(NetWorkspaceChanges {
                added: vec![String::from("src/widget.ts")],
                modified: vec![String::from("Cargo.toml")],
                deleted: vec![],
                all_changed: vec![String::from("src/widget.ts"), String::from("Cargo.toml")],
                insertions: 12,
                deletions: 2,
            }),
            verify_output_override: None,
        })
        .await;
    assert!(matches!(
        first,
        SubagentReceiptGateOutcome::Steer {
            reason: SteerReason::ScopeViolation,
            ..
        }
    ));

    // Bounce 2: scope retry exhausted, now verify fails once -> steer
    let second = gate
        .evaluate_on_settlement(EvaluateSettlementInput {
            child_thread_id: child_id.clone(),
            workspace_root: Some(dir.0.clone()),
            baseline: None,
            config: None,
            net_changes_override: Some(NetWorkspaceChanges {
                added: vec![String::from("src/widget.ts")],
                modified: vec![String::from("Cargo.toml")],
                deleted: vec![],
                all_changed: vec![String::from("src/widget.ts"), String::from("Cargo.toml")],
                insertions: 12,
                deletions: 2,
            }),
            verify_output_override: Some(VerifyCommandOutput {
                exit_code: 2,
                timed_out: false,
                duration_ms: 45,
                raw_output: format!("error TS2304: failed\n{}", "noise line\n".repeat(400)),
            }),
        })
        .await;
    assert!(matches!(
        second,
        SubagentReceiptGateOutcome::Steer {
            reason: SteerReason::VerifyFailed,
            ..
        }
    ));

    // Third settlement: both bounce budgets exhausted -> forced Finalize with <= 220-char receipt
    let third = gate
        .evaluate_on_settlement(EvaluateSettlementInput {
            child_thread_id: child_id.clone(),
            workspace_root: Some(dir.0.clone()),
            baseline: None,
            config: None,
            net_changes_override: Some(NetWorkspaceChanges {
                added: vec![String::from("src/widget.ts")],
                modified: vec![String::from("Cargo.toml")],
                deleted: vec![],
                all_changed: vec![String::from("src/widget.ts"), String::from("Cargo.toml")],
                insertions: 12,
                deletions: 2,
            }),
            verify_output_override: Some(VerifyCommandOutput {
                exit_code: 1,
                timed_out: false,
                duration_ms: 50,
                raw_output: String::from("still failing"),
            }),
        })
        .await;
    let SubagentReceiptGateOutcome::Finalize { receipt } = third else {
        return Err("expected Finalize after exhausting scope and verify bounce budgets".into());
    };
    assert_eq!(receipt.scope_status, ScopeStatus::Violation);
    assert_eq!(receipt.verify_status, VerifyStatus::Failed);
    assert_eq!(receipt.verify_exit_code, Some(1));
    assert!(receipt.receipt_text.starts_with("[Verified Receipt] "));
    assert!(receipt.receipt_text.chars().count() <= MAX_RECEIPT_TEXT_CHARS);
    assert_eq!(
        receipt.exported_symbol_summary.as_deref(),
        Some("renderWidget, WidgetProps")
    );
    assert_eq!(gate.get_verified_receipt(&child_id), Some(receipt));
    Ok(())
}
