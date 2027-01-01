use super::*;
use native::permission;
use std::time::Duration;

#[tokio::test]
async fn dismissed_live_question_then_scoped_approvals_resume_the_same_turn() -> TestResult {
    let (dir, sink) = fixture()?;
    let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
    exec.submit(&dispatch(&sink, "t", "codex")?, &dir.0)?;
    let (job, ctx) = claim(&exec)?;
    let mut turn = events::Turn::new(&sink, &ctx, &job);
    turn.turn_id = Some("native".into());
    turn.publish("running", None).await?;
    let mut rx = sink.subscribe_thread("t");
    let session = async {
        let questions = json!([{"id":"color","question":"Color?","allowCustomAnswer":false,
            "options":[{"label":"Blue","value":"b"}]}]);
        assert!(
            native::questions::ask(&job, &mut turn, &questions)
                .await?
                .is_none()
        );
        assert!(permission::ask(&job, &mut turn, "pi", "Continue?").await?);
        assert_eq!(
            permission::ask_decision(&job, &mut turn, "opencode", "Read?", permission::SESSION)
                .await?
                .as_deref(),
            Some("acceptForSession")
        );
        turn.publish("completed", None).await?;
        TestResult::Ok(())
    };
    let respond = async {
        for (index, decision) in ["cancel", "accept", "acceptForSession"].iter().enumerate() {
            let req = loop {
                let e = rx.recv().await?;
                if e.event.event_type == "runtime-request.updated"
                    && e.event.payload["status"] == "pending"
                {
                    break e.event.payload.clone();
                }
            };
            let id = &req["id"];
            let invalid = match index {
                0 => json!({"requestId":id,"answers":{"color":"Blue"}}),
                1 => json!({"requestId":id,"decision":"acceptForSession"}),
                _ => json!({"requestId":id,"decision":"acceptAlways"}),
            };
            let rejected = cmd(
                &format!("bad-{index}"),
                "t",
                "runtime-request.respond",
                invalid,
            )?;
            assert!(sink.decide_and_commit(rejected).is_err());
            let (kind, fields) = if index == 0 {
                ("thread.user-input.dismiss", json!({"requestId":id}))
            } else {
                (
                    "runtime-request.respond",
                    json!({"requestId":id,"decision":decision}),
                )
            };
            let reply = cmd(&format!("response-{index}"), "t", kind, fields)?;
            sink.decide_and_commit(reply.clone())?;
            sink.decide_and_commit(reply)?;
        }
        TestResult::Ok(())
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::try_join!(session, respond)
    })
    .await??;
    let counts = sink.kernel().read(|db| Ok(db.query_row(
        "SELECT count(*),count(DISTINCT q.node_id),sum(i.status='cancelled' AND n.status='cancelled'),
         sum(i.status='completed' AND n.status='completed')
         FROM orchestration_v2_projection_runtime_requests q
         JOIN orchestration_v2_projection_nodes n ON q.node_id=n.node_id
         JOIN orchestration_v2_projection_turn_items i ON q.node_id=i.node_id
         WHERE q.thread_id='t' AND q.status='resolved' AND n.runtime_request_id=q.runtime_request_id",
        [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?)))?))?;
    assert_eq!(counts, (3, 3, 1, 2));
    check_response(&sink, "succeeded")
}

fn check_response(sink: &EventSink, status: &str) -> TestResult {
    let effects = sink.kernel().read(|db| {
        let mut query = db.prepare(
            "SELECT status,json_extract(payload_json,'$.decision') FROM orchestration_v2_effect_outbox
             WHERE thread_id='t' AND effect_type='runtime-request.respond'")?;
        Ok(query.query_map([],|r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    assert_eq!(effects, [(status.to_owned(), "cancel".to_owned())]);
    Ok(())
}

#[tokio::test]
async fn terminal_turn_fences_a_response_before_the_waiter_can_claim_it() -> TestResult {
    for stop in [false, true] {
        let (dir, sink) = fixture()?;
        let exec = ProviderExecution::new(sink.clone(), PathBuf::new())?;
        exec.submit(&dispatch(&sink, "t", "codex")?, &dir.0)?;
        let (job, ctx) = claim(&exec)?;
        let mut turn = events::Turn::new(&sink, &ctx, &job);
        turn.publish("running", None).await?;
        let mut rx = sink.subscribe_thread("t");
        let questions = json!([{"id":"q","question":"Continue?"}]);
        // Drop the pending provider future at the publication boundary to simulate EOF.
        let id = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::select! {
                answer = native::questions::ask(&job, &mut turn, &questions) => {
                    answer?;
                    Err("premature resolution".into())
                }
                id = async {
                    loop {
                        let event = rx.recv().await?;
                        if event.event.event_type == "runtime-request.updated" {
                            return TestResult::Ok(event.event.payload["id"].clone());
                        }
                    }
                } => id,
            }
        })
        .await??;
        sink.decide_and_commit(cmd(
            "cancel",
            "t",
            "thread.user-input.dismiss",
            json!({"requestId":id}),
        )?)?;
        check_response(&sink, "pending")?;
        if stop {
            sink.decide_and_commit(cmd(
                "stop",
                "t",
                "run.interrupt",
                json!({"runId":job.run["id"]}),
            )?)?;
            check_response(&sink, "cancelled")?;
        } else {
            turn.publish("failed", Some("upstream EOF")).await?;
            check_response(&sink, "failed")?;
        }
    }
    Ok(())
}
