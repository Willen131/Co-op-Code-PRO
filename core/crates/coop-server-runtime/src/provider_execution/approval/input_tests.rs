use super::{tests::cmd, *};
use crate::provider_execution::{
    ProviderExecution,
    tests::{TestResult, fixture},
};
use coop_orchestrator::ClaimPlanOptions;
use std::path::PathBuf;

#[tokio::test]
async fn async_questions_survive_completion_and_accept_one_followup_message() -> TestResult {
    let (dir, sink) = fixture()?;
    let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    let tid = "codex-async";
    let commit = crate::provider_execution::tests::dispatch(&sink, tid, "codex")?;
    service.submit(&commit, &dir.0)?;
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
    let mut state = Turn::new(&sink, &ctx, &job);
    let question = json!({"type":"agentMessage","id":"call_q","delivery":"async",
    "text":"Choose a color\n- Azure\n- Coral\n\nProvide notes","questions":[
        {"title":"Choose a color","options":["Azure","Coral"]},
        {"title":"Provide notes","options":null}
    ]});
    let frame = |method: &str| {
        json!({"method":method,"params":{
            "threadId":"t","turnId":"a","item":question
        }})
    };
    let frames = [
        json!({"id":1,"result":{}}),
        json!({"id":2,"result":{"thread":{"id":"t"}}}),
        frame("item/started"),
        json!({"id":3,"result":{"turn":{"id":"a"}}}),
        frame("item/completed"),
        frame("item/completed"),
        json!({"method":"item/completed","params":{"threadId":"t","turnId":"a",
            "item":{"type":"agentMessage","id":"body","delivery":"async","text":"Still working."}}}),
        json!({"method":"turn/completed","params":{"threadId":"t",
            "turn":{"id":"a","status":"completed","items":[question]}}}),
    ].into_iter().map(|frame| format!("{frame}\n")).collect::<String>();
    let mut sent = Vec::new();
    timeout(
        Duration::from_secs(10),
        super::super::session(
            &JsonRpcRouter::default(),
            &job,
            &mut state,
            &mut sent,
            frames.as_bytes(),
        ),
    )
    .await??;
    assert!(state.pending_approval.is_none());
    assert_eq!(
        state.messages,
        vec![("body".into(), "Still working.".into())]
    );
    assert_eq!(std::str::from_utf8(&sent)?.lines().count(), 4);
    state.publish("completed", None).await?;
    let (count, id, raw): (i64, String, String) = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT count(*),q.runtime_request_id,i.payload_json
         FROM orchestration_v2_projection_runtime_requests q
         JOIN orchestration_v2_projection_turn_items i ON i.node_id=q.node_id AND i.thread_id=q.thread_id
         WHERE q.thread_id=?1 AND q.status='pending' AND i.type='user_input_request'
           AND json_extract(q.payload_json,'$.responseCapability.type')='message'",
        [tid], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)))?))?;
    assert_eq!(count, 1);
    let card: Value = serde_json::from_str(&raw)?;
    assert_eq!(card["questions"][0]["options"][1]["label"], "Coral");
    assert_eq!(card["questions"][1]["allowCustomAnswer"], true);
    let submit = |command| {
        cmd(
            command,
            tid,
            "runtime-request.respond",
            json!({"requestId":id,"answers":{"q0":"Coral","q1":"Use warm tones"}}),
        )
    };
    sink.decide_and_commit(submit("answer")?)?;
    assert!(sink.decide_and_commit(submit("again")?).is_err());
    let text: String =
        sink.kernel().read(|db| {
            Ok(db.query_row(
        "SELECT json_extract(payload_json,'$.text') FROM orchestration_v2_projection_messages
         WHERE thread_id=?1 AND message_id='async-answer:'||?2",
        (tid,&id), |row| row.get(0))?)
        })?;
    assert_eq!(
        text,
        "Choose a color\nCoral\n\nProvide notes\nUse warm tones"
    );
    Ok(())
}

#[tokio::test]
async fn codex_default_and_plan_collect_data_but_never_grant_url_or_mixed_permissions() -> TestResult
{
    for mode in ["default", "plan"] {
        let (dir, sink) = fixture()?;
        let service = ProviderExecution::new(sink.clone(), PathBuf::new())?;
        let tid = "codex-questions";
        sink.decide_and_commit(cmd(
            "thread",
            tid,
            "thread.create",
            json!({"projectId":"project","title":"test","providerInstanceId":"codex",
                "runtimeMode":"approval-required","interactionMode":mode}),
        )?)?;
        let commit = sink.decide_and_commit(cmd(
            "run",
            tid,
            "message.dispatch",
            json!({"messageId":"m","text":"Collect details",
                "modelSelection":{"instanceId":"codex","model":"test-model","options":[]},
                "dispatchMode":{"type":"start_immediately"}}),
        )?)?;
        service.submit(&commit, &dir.0)?;
        let store = service.pool.store();
        let row = store
            .claim_next(
                "worker",
                ClaimPlanOptions {
                    now_ms: 1_900_000_000_000,
                    ..Default::default()
                },
            )?
            .ok_or("no claim")?;
        let job = service
            .jobs
            .lock()
            .remove(&row.effect_id)
            .ok_or("missing job")?;
        let ctx = EffectExecutionContext::for_claim(store.clone(), row, "worker".into());
        let mut state = Turn::new(&sink, &ctx, &job);
        let mut events = sink.subscribe_thread(tid);
        let frames = r#"{"id":1,"result":{}}
{"id":2,"result":{"thread":{"id":"t"}}}
{"id":3,"result":{"turn":{"id":"a"}}}
{"id":4,"method":"item/tool/requestUserInput","params":{"threadId":"t","questions":[{"question":"Missing ID"}]}}
{"id":5,"method":"item/tool/requestUserInput","params":{"threadId":"t","turnId":"wrong","questions":[{"id":"q","question":"Stale"}]}}
{"id":6,"method":"mcpServer/elicitation/request","params":{"threadId":"t","mode":"form","url":"https://example.invalid","requestedSchema":{"type":"object","properties":{"count":{"type":"integer"}}}}}
{"id":7,"method":"mcpServer/elicitation/request","params":{"threadId":"t","mode":"form","requestedSchema":{"type":"object","properties":{"count":{"type":"integer"},"scope":{"enum":["once","session"]}}}}}
{"id":8,"method":"item/tool/requestUserInput","params":{"threadId":"t","questions":[{"id":"pick","header":" ","question":"Pick","multiple":true,"isOther":true,"options":[{"label":" A "},{"label":"B","description":null},{"label":"Other","isOther":true}]},{"id":"note","question":"Note","options":[],"isOther":false}]}}
{"id":9,"method":"mcpServer/elicitation/request","params":{"threadId":"t","turnId":"","mode":"form","requestedSchema":{"type":"object","properties":{"count":{"type":"integer"}},"required":["count"]}}}
{"method":"turn/completed","params":{"threadId":"t","turn":{"id":"a","status":"completed"}}}
"#;
        let rpc = JsonRpcRouter::default();
        let mut sent = Vec::new();
        let drive = async {
            super::super::session(&rpc, &job, &mut state, &mut sent, frames.as_bytes()).await?;
            TestResult::Ok(())
        };
        let answer = async {
            for (id, values) in [
                (
                    "pick",
                    json!({"pick":["A","B","自定义内容"],"note":"free text"}),
                ),
                ("count", json!({"count":"3"})),
            ] {
                let item = loop {
                    let ev = &events.recv().await?.event;
                    if ev.event_type == "turn-item.updated"
                        && ev.payload["type"] == "user_input_request"
                        && ev.payload["status"] == "waiting"
                    {
                        break ev.payload.clone();
                    }
                };
                let q = &item["questions"][0];
                assert_eq!(q["id"], id);
                if id == "pick" {
                    assert_eq!(q["header"], "Pick");
                    assert_eq!(q["options"][0], json!({"label":"A","description":""}));
                    assert_eq!(q["options"][1]["description"], "");
                    assert_eq!(q["options"][2]["isOther"], true);
                    assert_eq!(q["multiSelect"], true);
                    assert_eq!(q["allowCustomAnswer"], true);
                    assert_eq!(item["questions"][1]["allowCustomAnswer"], true);
                }
                sink.decide_and_commit(cmd(
                    id,
                    tid,
                    "runtime-request.respond",
                    json!({"requestId":item["requestId"],"answers":values}),
                )?)?;
            }
            TestResult::Ok(())
        };
        timeout(Duration::from_secs(10), async {
            tokio::try_join!(drive, answer)
        })
        .await??;
        let wire = std::str::from_utf8(&sent)?
            .lines()
            .map(serde_json::from_str::<Value>)
            .collect::<serde_json::Result<Vec<_>>>()?;
        assert_eq!(wire.len(), 10);
        assert_eq!(
            wire[2]["params"]["config"]["features.default_mode_request_user_input"],
            true
        );
        assert_eq!(wire[3]["params"]["collaborationMode"]["mode"], mode);
        assert_eq!(wire[3]["params"]["sandboxPolicy"]["type"], "readOnly");
        for (id, frame) in (4..10).zip(&wire[4..]) {
            assert_eq!(frame["id"], id);
        }
        assert_eq!(wire[4]["error"]["code"], -32602);
        assert_eq!(wire[5]["error"]["code"], -32602);
        let denied = if mode == "plan" { "decline" } else { "cancel" };
        assert_eq!(wire[6]["result"], json!({"action":denied}));
        assert_eq!(wire[7]["result"], json!({"action":denied}));
        assert_eq!(
            wire[8]["result"],
            json!({"answers":{
                "pick":{"answers":["A","B","自定义内容"]},"note":{"answers":["free text"]}
            }})
        );
        assert_eq!(
            wire[9]["result"],
            json!({"action":"accept","content":{"count":3}})
        );
        assert!(state.pending_approval.is_none());
    }
    Ok(())
}
