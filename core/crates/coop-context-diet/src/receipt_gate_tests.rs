use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn input_with(
    tid: &ThreadId,
    files: &[&str],
    verify: Option<VerifyCommandOutput>,
) -> EvaluateSettlementInput {
    let all_changed = files.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    EvaluateSettlementInput {
        child_thread_id: tid.clone(),
        workspace_root: None,
        baseline: None,
        config: None,
        net_changes_override: Some(NetWorkspaceChanges {
            modified: all_changed.clone(),
            all_changed,
            ..Default::default()
        }),
        verify_output_override: verify,
    }
}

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
    assert!(out.timed_out && out.exit_code == 124);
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

#[tokio::test]
async fn hard_bounce_cap_degrades_with_structured_unmet_items_and_never_resteers() -> TestResult {
    let gate = SubagentReceiptGate::new(VcsEngine::new(), None, 8).with_max_steer_bounces(1);
    let tid = ThreadId::new("sub_fuse_1")?;
    gate.register_gate_config(
        tid.clone(),
        SubagentGateConfig {
            allowed_paths: vec!["src/**".into()],
            verify_command: Some("cargo test".into()),
            workspace_root: None,
        },
    );
    let first = gate
        .evaluate_on_settlement(input_with(&tid, &["Cargo.toml"], None))
        .await;
    assert!(matches!(
        first,
        SubagentReceiptGateOutcome::Steer {
            reason: SteerReason::ScopeViolation,
            ..
        }
    ));
    gate.register_gate_config(
        tid.clone(),
        SubagentGateConfig {
            allowed_paths: vec!["src/**".into()],
            verify_command: Some("cargo test".into()),
            workspace_root: None,
        },
    );

    let fail_out = VerifyCommandOutput {
        exit_code: 2,
        timed_out: false,
        duration_ms: 15,
        raw_output: "error: boom".into(),
    };
    let second = gate
        .evaluate_on_settlement(input_with(&tid, &["src/a.rs"], Some(fail_out)))
        .await;
    let SubagentReceiptGateOutcome::Finalize { receipt } = second else {
        return Err("expected degraded Finalize at hard total bounce cap".into());
    };
    assert!(receipt.degraded_finalization && receipt.steer_bounces_used == 1);
    assert!(
        receipt.receipt_text.contains("degraded(1/1)")
            && receipt.receipt_text.chars().count() <= MAX_RECEIPT_TEXT_CHARS
    );
    assert_eq!(receipt.unmet_requirements.len(), 1);
    assert_eq!(
        receipt.unmet_requirements[0].kind,
        UnmetRequirementKind::VerifyFailed
    );
    assert_eq!(
        receipt.unmet_requirements[0].command.as_deref(),
        Some("cargo test")
    );
    assert_eq!(receipt.unmet_requirements[0].exit_code, Some(2));
    assert!(
        receipt.unmet_requirements[0]
            .output_snippet
            .as_deref()
            .is_some_and(|s| s.contains("boom"))
    );

    let timeout_out = VerifyCommandOutput {
        exit_code: 124,
        timed_out: true,
        duration_ms: 120,
        raw_output: "timed out".into(),
    };
    let third = gate
        .evaluate_on_settlement(input_with(&tid, &["Cargo.toml"], Some(timeout_out)))
        .await;
    let SubagentReceiptGateOutcome::Finalize { receipt: replay } = third else {
        return Err("expected circuit breaker to block further Steer bounces".into());
    };
    assert!(replay.degraded_finalization && replay.unmet_requirements.len() == 2);
    assert_eq!(
        replay.unmet_requirements[0].kind,
        UnmetRequirementKind::ScopeViolation
    );
    assert_eq!(replay.unmet_requirements[0].paths, vec!["Cargo.toml"]);
    assert_eq!(
        replay.unmet_requirements[1].kind,
        UnmetRequirementKind::VerifyTimedOut
    );
    Ok(())
}

#[tokio::test]
async fn clean_settlement_after_bounce_omits_degraded_fields() -> TestResult {
    let gate = SubagentReceiptGate::default();
    let tid = ThreadId::new("sub_clean_1")?;
    gate.register_gate_config(
        tid.clone(),
        SubagentGateConfig {
            allowed_paths: vec!["src/**".into()],
            verify_command: Some("echo ok".into()),
            workspace_root: None,
        },
    );
    assert!(matches!(
        gate.evaluate_on_settlement(input_with(&tid, &["README.md"], None))
            .await,
        SubagentReceiptGateOutcome::Steer {
            reason: SteerReason::ScopeViolation,
            ..
        }
    ));
    let ok = VerifyCommandOutput {
        exit_code: 0,
        timed_out: false,
        duration_ms: 5,
        raw_output: "ok".into(),
    };
    let SubagentReceiptGateOutcome::Finalize { receipt } = gate
        .evaluate_on_settlement(input_with(&tid, &["src/lib.rs"], Some(ok)))
        .await
    else {
        return Err("expected Finalize on clean settlement".into());
    };
    assert!(
        !receipt.degraded_finalization
            && receipt.steer_bounces_used == 1
            && receipt.unmet_requirements.is_empty()
    );
    let json = serde_json::to_value(&receipt)?;
    assert!(
        json.get("degraded_finalization").is_none() && json.get("unmet_requirements").is_none()
    );
    Ok(())
}

#[test]
fn active_bounce_budget_survives_capacity_pressure() -> TestResult {
    let gate = SubagentReceiptGate::new(VcsEngine::new(), None, 1);
    let first = ThreadId::new("first")?;
    let next = ThreadId::new("next")?;
    assert!(gate.try_consume_bounce(&first, SteerReason::ScopeViolation));
    assert!(!gate.try_consume_bounce(&next, SteerReason::ScopeViolation));
    assert!(!gate.try_consume_bounce(&first, SteerReason::ScopeViolation));
    gate.clear_gate_state(&first);
    assert!(gate.try_consume_bounce(&next, SteerReason::ScopeViolation));
    Ok(())
}
