use super::*;
use crate::{
    EffectExecutionContext, EffectOutcome, EventSink,
    provider_execution::{
        Job, ProviderExecution,
        events::{PlanStep, ToolKind, ToolSpec},
        recovery::publish_outcome,
        tests::{Fixture, TestResult, dispatch, review_fixture},
    },
    provider_registry::BUILT_IN_USAGE_DRIVER_KINDS,
};
use coop_orchestrator::ClaimPlanOptions;
use serde_json::json;

fn setup() -> TestResult<(Fixture, EventSink, EffectExecutionContext, Job)> {
    let (dir, sink) = review_fixture()?;
    let service = ProviderExecution::new(sink.clone(), std::path::PathBuf::new())?;
    service.submit(&dispatch(&sink, "terminal", "codex")?, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_900_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let job = service
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?;
    let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    Ok((dir, sink, ctx, job.for_recovery("prompt".into())))
}

#[tokio::test]
async fn failed_tools_override_empty_success_once_and_publish_only_counts() -> TestResult {
    let (_dir, sink, ctx, job) = setup()?;
    let mut turn = Turn::new(&sink, &ctx, &job);
    turn.turn_id = Some("native".into());
    turn.publish("running", None).await?;
    turn.append_reasoning("thought", "private reasoning", None)
        .await?;
    turn.messages.push(("message".into(), " \t\n".into()));
    let call = |status| ToolSpec::dynamic(status, Some("private"), Some(&json!("input")), None);
    turn.upsert_tool_item("one", call(ToolStatus::Completed))
        .await?;
    turn.terminal_result(Ok(()))?;
    for _ in 0..2 {
        turn.upsert_tool_item(
            "two",
            ToolSpec {
                status: ToolStatus::Failed,
                kind: ToolKind::FileChange {
                    file_name: None,
                    changes: None,
                    diff: None,
                },
            },
        )
        .await?;
        assert!(turn.terminal_result(Ok(())).is_err());
    }
    turn.upsert_tool_item("three", call(ToolStatus::Running))
        .await?;
    turn.upsert_tool_item("three", call(ToolStatus::Cancelled))
        .await?;
    turn.upsert_tool_item("four", call(ToolStatus::Interrupted))
        .await?;
    let earlier = Err(ProviderExecError::failed("original provider failure"));
    assert_eq!(turn.terminal_result(earlier.clone()), earlier);
    let outcome = publish_outcome(&job, &mut turn, Ok(())).await?;
    let EffectOutcome::Failed { reason } = outcome else {
        return Err("empty success must fail".into());
    };
    assert_eq!(
        reason,
        "Provider returned no assistant output or proposed plan (succeeded=1, failed=1, cancelled=2, policy_denied=0, unfinished_todo=false, delegated=false)"
    );
    let persisted: (String, String, String) = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT status, json_extract(payload_json,'$.error'), json_extract(payload_json,'$.failure.message')
             FROM orchestration_v2_projection_runs WHERE run_id=?1",
            [job.run["id"].as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    })?;
    assert_eq!(persisted, ("failed".into(), reason.clone(), reason));
    Ok(())
}

#[tokio::test]
async fn current_checklist_and_proposal_control_empty_completion() -> TestResult {
    let (_dir, sink, ctx, job) = setup()?;
    let mut turn = Turn::new(&sink, &ctx, &job);
    turn.turn_id = Some("native".into());
    turn.publish("running", None).await?;
    for (key, status, unfinished) in [
        ("old", "pending", true),
        ("replacement", "completed", false),
        ("next", "running", true),
    ] {
        turn.upsert_todo_plan(key, vec![PlanStep::new("work", status)], None, None)
            .await?;
        assert_eq!(turn.terminal_result(Ok(())).is_err(), unfinished);
    }
    turn.upsert_proposed_plan("p", "\n ", false).await?;
    assert!(turn.terminal_result(Ok(())).is_err());
    turn.upsert_proposed_plan("p", "Plan", true).await?;
    turn.terminal_result(Ok(()))?;
    turn.upsert_proposed_plan("p", "   ", true).await?;
    assert!(turn.terminal_result(Ok(())).is_err());
    turn.messages.push(("assistant".into(), "Answer".into()));
    turn.complete_message(0).await?;
    turn.terminal_result(Ok(()))?;
    turn.messages[0].1.clear();
    assert!(turn.terminal_result(Ok(())).is_err());
    Ok(())
}

#[tokio::test]
async fn delegated_turns_require_real_output_across_drivers_and_custom_instances() -> TestResult {
    let (_dir, sink, ctx, mut job) = setup()?;
    job.run["providerInstanceId"] = json!("custom");
    job.run["delegatedTaskId"] = json!("private-task");
    for driver in BUILT_IN_USAGE_DRIVER_KINDS {
        job.driver = driver.into();
        let mut turn = Turn::new(&sink, &ctx, &job);
        let Err(ProviderExecError::Failed(reason)) = turn.terminal_result(Ok(())) else {
            return Err(format!("{driver} accepted empty delegated result").into());
        };
        assert!(reason.contains("delegated=true") && !reason.contains("private-task"));
        turn.messages.push(("m".into(), "reply".into()));
        turn.terminal_result(Ok(()))?;
        turn.messages.clear();
        turn.compaction.completed = true;
        turn.terminal_result(Ok(()))?;
    }
    job.text = "/compact".into();
    let mut turn = Turn::new(&sink, &ctx, &job);
    assert_eq!(
        turn.terminal_result(Ok(())),
        Err("Provider did not confirm context compaction".into())
    );
    turn.compaction.completed = true;
    turn.terminal_result(Ok(()))?;
    Ok(())
}

#[tokio::test]
async fn denial_limits_are_independent_of_budgets_and_cancellation_wins() -> TestResult {
    let (_dir, sink, ctx, job) = setup()?;
    for sequence in [vec![0, 1, 0, 2, 0], vec![1, 2, 3, 4, 5, 6]] {
        let mut turn = Turn::new(&sink, &ctx, &job);
        assert!(turn.budget.is_none());
        turn.record_policy_denial(0);
        turn.record_policy_denial(0);
        turn.reset_policy_denials();
        assert!(turn.had_policy_denial());
        assert!(!turn.has_meaningful_progress());
        assert!(turn.terminal_result(Ok(())).is_err());
        turn.messages.push(("m".into(), "reply".into()));
        turn.terminal_result(Ok(()))?;
        for signature in &sequence {
            turn.check_policy_denials()?;
            turn.record_policy_denial(*signature);
        }
        let failure = turn.check_policy_denials();
        assert_eq!(
            failure,
            Err(ProviderExecError::failed(format!(
                "Repeated tool requests denied by policy (succeeded=0, failed=0, cancelled=0, policy_denied={})",
                sequence.len() + 2
            )))
        );
        assert_eq!(turn.terminal_result(Err("private stderr".into())), failure);
        job.cancel.send_replace(true);
        assert_eq!(
            turn.terminal_result(Ok(())),
            Err(ProviderExecError::Interrupted)
        );
        job.cancel.send_replace(false);
    }
    Ok(())
}
