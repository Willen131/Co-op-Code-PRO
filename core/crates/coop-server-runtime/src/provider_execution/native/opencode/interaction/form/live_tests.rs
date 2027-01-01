use super::*;
use crate::provider_execution::{
    programs::{Program, Programs},
    tests::{TestResult, dispatch, fixture},
};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope};

#[tokio::test]
async fn mixed_form_uses_one_request_and_keeps_native_and_custom_answers_together() -> TestResult {
    let (dir, sink) = fixture()?;
    let program = Program {
        driver: "opencode",
        path: Default::default(),
        args: vec![],
        auth_method: None,
        environment: vec![],
    };
    let service = crate::ProviderExecution::configured(
        sink.clone(),
        None,
        None,
        Default::default(),
        None,
        Programs::from([("opencode".into(), program)]),
    )?;
    let mut commit = dispatch(&sink, "forms", "opencode")?;
    for row in &mut commit.events {
        if row.event.event_type == "run.created" {
            row.event.payload["modelSelection"] =
                json!({"instanceId":"opencode","model":"openai/gpt-4o","options":[]});
        }
    }
    service.submit(&commit, &dir.0)?;
    let store = service.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_800_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let job = service
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?;
    let ctx = crate::EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = Turn::new(&sink, &ctx, &job);
    state.thread_id = Some("session".into());
    state.turn_id = Some("turn".into());
    state.publish("running", None).await?;
    let mut events = sink.subscribe_thread(&job.thread);
    let drive = async {
        let v1 = json!([{"question":"Targets","multiple":true,"custom":true,
            "options":[{"label":"Web"}]}]);
        let answers = collect(&job, &mut state, &v1)
            .await?
            .ok_or("missing v1 answer")?;
        assert_eq!(answers.ordered, [vec!["Web", "custom"]]);
        let form = json!({"title":"Settings","fields":[
            {"key":"targets","title":"Targets","type":"multiselect","minItems":1,"maxItems":3,
             "custom":true,"options":[{"value":"w","label":"Web"}]},
            {"key":"enabled","type":"boolean","required":true},
            {"key":"count","type":"integer","minimum":1,"required":true}
        ]});
        let answer = ask(&job, &mut state, &form)
            .await?
            .ok_or("missing v2 answer")?;
        assert_eq!(
            answer,
            json!({"targets":["w","custom"],"enabled":false,"count":4})
        );
        assert_eq!(ask(&job, &mut state, &form).await?, None);
        TestResult::Ok(())
    };
    let answer = async {
        for index in 0..3 {
            let item = loop {
                let event = events.recv().await?;
                let item = &event.event.payload;
                if event.event.event_type == "turn-item.updated"
                    && item["type"] == "user_input_request"
                    && item["status"] == "waiting"
                {
                    break item.clone();
                }
            };
            let prompts = item["questions"].as_array().ok_or("questions")?;
            assert_eq!(prompts[0]["allowCustomAnswerWithOptions"], true);
            assert_eq!(prompts[0]["multiSelect"], true);
            let mut fields = json!({"requestId":item["requestId"]});
            let mut command = "runtime-request.respond";
            if index == 0 {
                assert_eq!(prompts.len(), 1);
                fields["answers"] = json!({"q0":["Web","custom"]});
            } else {
                assert_eq!(prompts.len(), 3);
                assert_eq!(prompts[0]["question"], "Settings\n\nTargets");
                assert_eq!(prompts[0]["maxSelections"], 3);
                assert_eq!(prompts[1]["id"], "enabled");
                assert_eq!(prompts[2]["id"], "count");
                if index == 1 {
                    fields["answers"] =
                        json!({"targets":["w","custom"],"enabled":"false","count":"4"});
                } else {
                    command = "thread.user-input.dismiss";
                }
            }
            sink.decide_and_commit(CommandEnvelope {
                command_id: format!("answer-{index}"),
                thread_id: job.thread.clone(),
                command: OrchestrationCommand {
                    command_type: command.into(),
                    fields: serde_json::from_value(fields)?,
                },
                occurred_at: "2026-12-01T01:02:04.000Z".into(),
                existing_receipt: None,
                max_runtime_mode_ceiling: None,
                parent_read_only: false,
            })?;
        }
        TestResult::Ok(())
    };
    timeout(Duration::from_secs(10), async {
        tokio::try_join!(drive, answer)
    })
    .await??;
    assert!(state.pending_approval.is_none());
    let count: i64 = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT count(*) FROM orchestration_v2_effect_outbox WHERE thread_id=?1
         AND effect_type='runtime-request.respond' AND status='succeeded' AND attempt_count=1",
            [&job.thread],
            |r| r.get(0),
        )?)
    })?;
    assert_eq!(count, 3);
    Ok(())
}
