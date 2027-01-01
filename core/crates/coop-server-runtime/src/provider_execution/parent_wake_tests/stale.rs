use super::*;

fn parent_run(sink: &EventSink, message: &str) -> TestResult<Value> {
    let raw: String = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT r.payload_json FROM orchestration_v2_projection_runs r
             JOIN orchestration_v2_projection_messages m ON m.thread_id=r.thread_id AND m.run_id=r.run_id
             WHERE r.thread_id='p' AND m.message_id=?1",
            [message],
            |row| row.get(0),
        )?)
    })?;
    Ok(serde_json::from_str(&raw)?)
}

pub(super) fn assert_cancelled(
    sink: &EventSink,
    commit: &crate::CommitCommandResult,
    wake: &str,
) -> TestResult {
    let run = parent_run(sink, wake)?;
    assert_eq!(run["status"], "cancelled");
    assert_eq!(run["queueHeld"], false);
    assert!(run["queuePosition"].is_null());
    assert!(run["completedAt"].is_string());
    assert!(commit.events.iter().any(|e| {
        e.event.base.thread_id == "p"
            && e.event.event_type == "run.updated"
            && e.event.payload == run
    }));
    Ok(())
}

#[tokio::test]
async fn answer_committed_before_dispatch_blocks_a_late_server_wake() -> TestResult {
    let (_dir, sink, _exec, job, _ctx) = spawn_child("parent").await?;
    let child = job.thread.clone();
    sink.kernel().submit_write(move |tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runtime_requests
             (runtime_request_id,thread_id,node_id,kind,status,created_at,resolved_at,payload_json)
             VALUES ('late',?1,'node:late','user_input','resolved','now','now',
                     json_object('id','late','kind','user_input','status','resolved'))",
            [child],
        )?;
        Ok(())
    })?;
    let late = cmd(
        "request-wake:late",
        "p",
        "message.dispatch",
        json!({"messageId":"request-wake:late","text":"stale","createdBy":"agent",
            "creationSource":"server","senderThreadId":job.thread,"attachments":[],
            "dispatchMode":{"type":"queue_after_active"}}),
    )?;
    assert!(matches!(
        sink.decide_and_commit(late),
        Err(coop_sqlite::SqliteError::WriteRejected { reason })
            if reason == "child request no longer needs a parent wake"
    ));
    let queued: i64 = sink.kernel().read(|db| {
        Ok(db.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_runs WHERE thread_id='p' AND status='queued'",
            [],
            |row| row.get(0),
        )?)
    })?;
    assert_eq!(queued, 0);
    Ok(())
}

#[tokio::test]
async fn approval_expiry_cancels_only_unstarted_wakes_and_preserves_user_queue() -> TestResult {
    for start_first in [false, true] {
        let (_dir, sink, _exec, job, ctx) = spawn_child("parent").await?;
        let mut state = events::Turn::new(&sink, &ctx, &job);
        state.turn_id = Some("turn".into());
        state.publish("running", None).await?;
        let mut parent = sink.subscribe_thread("p");
        let ask = async {
            let result = native::permission::ask(&job, &mut state, "codex", "Approve").await;
            assert!(matches!(result, Err(ProviderExecError::Interrupted)));
            TestResult::Ok(())
        };
        let expire = async {
            let wake = loop {
                let e = parent.recv().await?;
                if e.event.event_type == "message.updated"
                    && let Some(id) = e.event.payload["id"].as_str()
                    && id.starts_with("request-wake:")
                {
                    break id.to_owned();
                }
            };
            sink.decide_and_commit(cmd(
                "request-wake:manual",
                "p",
                "message.dispatch",
                json!({"messageId":"request-wake:manual","text":"keep me","attachments":[],
                    "dispatchMode":{"type":"queue_after_active"}}),
            )?)?;
            sink.decide_and_commit(cmd(
                "stop-parent",
                "p",
                "thread.stop",
                json!({"stopDelegatedTasks":false}),
            )?)?;
            assert_eq!(parent_run(&sink, &wake)?["queueHeld"], true);
            if start_first {
                sink.decide_and_commit(cmd("resume", "p", "queue.resume", json!({}))?)?;
                assert_eq!(parent_run(&sink, &wake)?["status"], "starting");
            }
            let manual = parent_run(&sink, "request-wake:manual")?;
            assert_eq!(manual["status"], "queued");
            let stop = sink.decide_and_commit(cmd(
                "stop-child",
                &job.thread,
                "thread.stop",
                json!({}),
            )?)?;
            assert!(stop.events.iter().any(|e| {
                e.event.event_type == "runtime-request.updated"
                    && e.event.payload["status"] == "expired"
            }));
            if start_first {
                assert_eq!(parent_run(&sink, &wake)?["status"], "starting");
            } else {
                assert_cancelled(&sink, &stop, &wake)?;
            }
            assert_eq!(parent_run(&sink, "request-wake:manual")?, manual);
            TestResult::Ok(())
        };
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            tokio::try_join!(ask, expire)
        })
        .await??;
    }
    Ok(())
}
