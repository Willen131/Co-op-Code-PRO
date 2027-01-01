use super::*;
use crate::provider_execution::{
    ProviderExecution,
    tests::{TestResult, dispatch, fixture},
};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope};
use std::path::PathBuf;

#[test]
fn only_claim_the_active_root_session_once() {
    let mut seen = HashSet::new();
    let mut frame = json!({"id":3,"params":{"sessionId":"s"}});
    assert!(!claim(&frame, None, &mut seen));
    assert!(!claim(&frame, Some("other"), &mut seen));
    let mut replay = frame.clone();
    replay["params"]["_meta"] = json!({"isReplay":true});
    assert!(!claim(&replay, Some("s"), &mut seen));
    for path in ["/params", "/params/toolCall", "/params/update"] {
        let mut child = frame.clone();
        child["params"]["toolCall"] = json!({});
        child["params"]["update"] = json!({});
        if let Some(scope) = child.pointer_mut(path) {
            scope["_meta"] = json!({"cognition.ai/subagent_context":{"parentAgentId":"a"}});
        }
        assert!(!claim(&child, Some("s"), &mut seen));
    }
    assert!(claim(&frame, Some("s"), &mut seen));
    assert!(!claim(&frame, Some("s"), &mut seen));
    frame["id"] = json!("3");
    assert!(claim(&frame, Some("s"), &mut seen));
    for id in [json!(" "), json!("x".repeat(257)), json!({}), json!(1.5)] {
        assert!(!valid_id(&id));
    }
}

#[test]
fn form_owner_can_be_implicit_but_never_conflicting() {
    let mut seen = HashSet::new();
    for (i, params) in [
        json!({}),
        json!({"_meta":{"sessionId":"s"}}),
        json!({"sessionId":"s"}),
    ]
    .into_iter()
    .enumerate()
    {
        let frame = json!({"id":i,"method":"elicitation/create","params":params});
        assert!(claim(&frame, Some("s"), &mut seen));
    }
    for params in [
        json!({"sessionId":"x"}),
        json!({"sessionId":"s","_meta":{"sessionId":"x"}}),
        json!({"_meta":{"parentAgentId":"child"}}),
        json!({"sessionId":null}),
    ] {
        let frame = json!({"id":42,"method":"session/elicitation","params":params});
        assert!(!claim(&frame, Some("s"), &mut seen));
    }
    for (index, method) in [
        "session/requestElicitation",
        "session/request_elicitation",
        "session/elicitation/create",
        "session/requestUserInput",
    ]
    .into_iter()
    .enumerate()
    {
        let mut frame =
            json!({"id":index + 20,"method":method,"params":{"_meta":{"session_id":"x"}}});
        assert!(!claim(&frame, Some("s"), &mut seen));
        frame["params"]["_meta"]["session_id"] = json!("s");
        assert!(claim(&frame, Some("s"), &mut seen));
        assert!(!claim(&frame, Some("s"), &mut seen));
    }
    assert!(!claim(
        &json!({"id":42,"method":"session/request_permission","params":{}}),
        Some("s"),
        &mut seen
    ));
}

#[test]
fn grok_answers_are_keyed_by_text_without_collapsing_multiple_choices() -> TestResult {
    let questions = question_list(&json!({"questions":[
        {"id":"a","question":"Where?"},{"id":"b","question":"When?","multiSelect":true}
    ]}))
    .ok_or("missing list")?;
    let answers = questions::Answers {
        ordered: vec![vec!["here".into()], vec!["now".into(), "later".into()]],
        fields: json!({"a":"here","b":["now","later"]}),
    };
    let result = question_result(grok_keys(&questions), Some(answers));
    assert_eq!(result["outcome"], "accepted");
    assert_eq!(
        result["answers"],
        json!({"Where?":"here","When?":["now","later"]})
    );
    assert_eq!(
        question_result(grok_keys(&questions), None),
        json!({"outcome":"cancelled"})
    );
    assert!(grok_keys(&json!([{"question":"Q"},{"question":"Q"}])).is_none());
    let multi = json!([{"question":"Choose","multiSelect":true}]);
    let single = questions::Answers {
        ordered: vec![vec!["one".into()]],
        fields: json!({"q0":["one"]}),
    };
    assert_eq!(
        question_result(grok_keys(&multi), Some(single))["answers"]["Choose"],
        json!(["one"])
    );
    assert!(question_list(&json!({"questions":[],"question":"Q"})).is_none());
    Ok(())
}

#[tokio::test]
async fn full_access_replay_still_waits_for_plan_consent_and_typed_form_answers() -> TestResult {
    for (read_only, tagged) in [(false, false), (true, false), (true, true)] {
        replay_plan_and_forms(read_only, tagged).await?;
    }
    Ok(())
}

async fn replay_plan_and_forms(read_only: bool, tagged: bool) -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    exec.refresh_programs(
        [(
            "grok-work".into(),
            Program {
                driver: "grok",
                path: dir.0.join("unused"),
                args: vec![],
                environment: vec![],
                auth_method: None,
            },
        )]
        .into(),
    );
    exec.submit(&dispatch(&sink, "t", "grok-work")?, &dir.0)?;
    let store = exec.pool.store();
    let row = store
        .claim_next(
            "worker",
            ClaimPlanOptions {
                now_ms: 1_900_000_000_000,
                ..Default::default()
            },
        )?
        .ok_or("missing claim")?;
    let mut job = exec
        .jobs
        .lock()
        .remove(&row.effect_id)
        .ok_or("missing job")?
        .for_recovery("test".into());
    job.access.mode = RuntimeMode::FullAccess;
    job.access.read_only = read_only;
    job.access.tagged_read_only = tagged;
    let effect = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
    let mut state = Turn::new(&sink, &effect, &job);
    running(&job, &mut state, "s".into()).await?;
    let mut rx = sink.subscribe_thread("t");
    let session = async {
        let mut ctx = Prompt {
            job: &job,
            state: &mut state,
            driver: "grok",
            generation: acp::AcpProtocolGeneration::V2,
            prompt_steer: false,
        };
        let mut seen = HashSet::new();
        let malformed = acp::build_jsonrpc_request(
            100,
            "session/requestUserInput",
            json!({"questions":[{"question":"Invalid","options":[{"label":" "}]}]}),
        );
        let reply = respond(
            Some(&mut ctx),
            &mut seen,
            "session/requestUserInput",
            &malformed,
        )
        .await?;
        assert_eq!(reply["error"]["code"], -32602);
        let form = json!({"mode":"form","message":"Configure","requestedSchema":{
            "type":"object","properties":{"count":{"type":"integer","default":2}},
            "required":["count"]
        }});
        for (id, method, mut params, expected) in [
            (
                1,
                "x.ai/exit_plan_mode",
                json!({"planContent":"Edit x"}),
                Value::Null,
            ),
            (
                2,
                "_x.ai/exit_plan_mode",
                json!({"plan":"Edit y"}),
                json!({"outcome":"approved"}),
            ),
            (
                3,
                "_x.ai/ask_user_question",
                json!({"question":"Proceed?"}),
                json!({"outcome":"accepted","answers":{"Proceed?":"Yes"},"annotations":{}}),
            ),
            (
                4,
                "elicitation/create",
                form.clone(),
                json!({"action":"accept","content":{"count":7}}),
            ),
            (5, "session/elicitation", form, json!({"action":"cancel"})),
            (
                6,
                "session/request_user_input",
                json!({"question":{"id":"note","question":"Notes?"}}),
                json!({"answers":{"note":"Done"}}),
            ),
            (
                7,
                "session/requestElicitation",
                json!({"mode":"form","requestedSchema":{"type":"object","required":["q1"],
                    "properties":{"other":{"type":"string","pattern":"^[a-z]+$"},
                    "q1":{"type":"array","items":{"type":"string","enum":["blue","red","other"]},
                    "minItems":1,"maxItems":2}}}}),
                json!({"action":"accept","content":{"q1":["blue","red"],"other":"green"}}),
            ),
        ] {
            if id == 5 {
                params["_meta"] = json!({"sessionId":"s"});
            } else if id != 4 {
                params["sessionId"] = json!("s");
            }
            let frame = acp::build_jsonrpc_request(id, method, params);
            let reply = respond(Some(&mut ctx), &mut seen, method, &frame).await?;
            assert_eq!(reply["id"], id);
            if id == 1 || (tagged && id == 2) {
                assert!(reply.get("result").is_none());
                assert_eq!(reply["error"]["code"], -32000);
            } else {
                assert_eq!(reply["result"], expected);
            }
            let duplicate = respond(Some(&mut ctx), &mut seen, method, &frame).await?;
            assert_eq!(duplicate["error"]["code"], -32602);
        }
        TestResult::Ok(())
    };
    let user = async {
        for (index, mut fields) in [
            json!({"decision":"decline"}),
            json!({"decision":"accept"}),
            json!({"answers":{"q0":"Yes"}}),
            json!({"answers":{"count":"7"}}),
            json!({}),
            json!({"answers":{"note":"Done"}}),
            json!({"answers":{"q1":["blue","red","green"]}}),
        ]
        .into_iter()
        .enumerate()
        {
            if tagged && index < 2 {
                continue;
            }
            let req = loop {
                let event = rx.recv().await?;
                if event.event.event_type == "runtime-request.updated"
                    && event.event.payload["status"] == "pending"
                {
                    break event.event.payload.clone();
                }
            };
            assert_eq!(
                req["kind"],
                if index < 2 {
                    "permission"
                } else {
                    "user_input"
                }
            );
            fields["requestId"] = req["id"].clone();
            let method = if index == 4 {
                "thread.user-input.dismiss"
            } else {
                "runtime-request.respond"
            };
            sink.decide_and_commit(CommandEnvelope {
                command_id: format!("answer-{index}"),
                thread_id: "t".into(),
                command: OrchestrationCommand {
                    command_type: method.into(),
                    fields: serde_json::from_value(fields)?,
                },
                occurred_at: "2026-12-01T02:02:03.000Z".into(),
                existing_receipt: None,
                max_runtime_mode_ceiling: None,
                parent_read_only: false,
            })?;
        }
        TestResult::Ok(())
    };
    timeout(Duration::from_secs(15), async {
        tokio::try_join!(session, user)
    })
    .await??;
    Ok(())
}
