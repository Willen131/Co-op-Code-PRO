use super::*;

fn result(commit: &CommitCommandResult) -> TestResult<&Value> {
    let mut results = commit.events.iter().filter(|e| {
        e.event.event_type == "turn-item.updated"
            && e.event.payload["type"] == "run_interrupt_result"
    });
    let item = results.next().ok_or("missing interrupt result")?;
    assert!(results.next().is_none());
    Ok(&item.event.payload)
}

#[test]
fn parent_cancel_publishes_and_persists_once_even_without_reason() -> TestResult {
    let dir = TempDb::new("parent-cancel");
    let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(create_thread_cmd("create", "parent"))?;
    sink.decide_and_commit(dispatch_cmd("dispatch", "parent", "message"))?;
    for (key, reason, expected) in [
        ("absent", None, ""),
        ("blank", Some(" \t\n "), ""),
        ("explained", Some("  done  "), "done"),
    ] {
        let launch = sink.decide_and_commit(cmd(
            key,
            "parent",
            "delegated_task.request",
            json!({
                "parentRunId":"run:dispatch","parentNodeId":"node:dispatch","task":"audit",
                "runtimeMode":"approval-required","interactionMode":"default",
                "modelSelection":{"instanceId":"codex","model":"gpt-5"}
            }),
        ))?;
        let run = &launch
            .events
            .iter()
            .find(|e| e.event.event_type == "run.created")
            .ok_or("missing child run")?
            .event
            .payload;
        let child = run["threadId"].as_str().ok_or("missing child thread")?;
        let mut fields = json!({
            "taskId":run["delegatedTaskId"],"parentThreadId":"parent","runId":run["id"]
        });
        if let Some(reason) = reason {
            fields["reason"] = json!(reason);
        }
        let cancel = cmd(&format!("cancel-{key}"), child, "run.interrupt", fields);
        let mut live = sink.subscribe_thread(child);
        let commit = sink.decide_agent_cancellation(cancel.clone())?;
        assert!(commit.committed);
        let item = result(&commit)?;
        assert_eq!(item["interruptSource"], "parent_cancel");
        assert_eq!(item["message"], expected);
        assert_eq!(item["nodeId"], run["rootNodeId"]);
        assert_eq!(item["status"], "completed");
        let update = commit
            .events
            .iter()
            .find(|e| e.event.event_type == "run.updated" && e.event.payload["id"] == run["id"])
            .ok_or("missing interrupted run")?;
        assert_eq!(update.event.payload["status"], "interrupted");
        assert_eq!(
            update.event.payload.get("reason"),
            (!expected.is_empty()).then(|| json!(expected)).as_ref()
        );
        for event in commit.events.iter().filter(|e| e.stream_id == child) {
            assert_eq!(live.try_recv()?.as_ref(), event);
        }
        assert!(!sink.decide_agent_cancellation(cancel)?.committed);
        assert!(matches!(
            live.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        let stored: Vec<String> = kernel.read(|db| {
            let mut stmt = db.prepare(
                "SELECT payload_json FROM orchestration_v2_projection_turn_items
                 WHERE thread_id=?1 AND type='run_interrupt_result'",
            )?;
            Ok(stmt
                .query_map([child], |row| row.get(0))?
                .collect::<Result<_, _>>()?)
        })?;
        assert_eq!(stored.len(), 1);
        assert_eq!(&serde_json::from_str::<Value>(&stored[0])?, item);
    }
    kernel.shutdown()?;
    Ok(())
}

fn seed_pending(kernel: &SqliteKernel, kind: &'static str) -> TestResult {
    kernel.submit_write(move |tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_turn_items
             (thread_id,turn_item_id,run_id,node_id,ordinal,type,status,updated_at,payload_json)
             VALUES ('t','pending','run:start','node:start',5,?1,'pending','now',
                 json_object('id','pending','threadId','t','runId','run:start','nodeId','node:start',
                    'type',?1,'status','pending','ordinal',5,'message','original'))",
            [kind],
        )?;
        Ok(())
    })?;
    Ok(())
}

#[test]
fn agent_budget_marks_new_or_pending_results_without_duplicates() -> TestResult {
    for pending in [false, true] {
        let dir = TempDb::new("guard");
        let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(Arc::clone(&kernel));
        sink.decide_and_commit(create_thread_cmd("create", "t"))?;
        sink.decide_and_commit(dispatch_cmd("start", "t", "message"))?;
        if pending {
            seed_pending(&kernel, "run_interrupt_result")?;
        }
        let commit = sink.decide_agent_cancellation(cmd(
            "cancel",
            "t",
            "run.interrupt",
            json!({"runId":"run:start","reason":"tool limit","interruptSource":"user"}),
        ))?;
        let item = result(&commit)?;
        assert_eq!(item["interruptSource"], "budget_guard");
        assert_eq!(item["message"], "tool limit");
        assert_eq!(
            item["id"],
            if pending {
                "pending"
            } else {
                "interrupt:cancel"
            }
        );
        kernel.shutdown()?;
    }
    Ok(())
}

#[test]
fn ordinary_stop_preserves_requests_and_cannot_forge_agent_provenance() -> TestResult {
    for kind in ["run_interrupt_request", "run_interrupt_result"] {
        let dir = TempDb::new("stop");
        let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
        let sink = EventSink::new(Arc::clone(&kernel));
        sink.decide_and_commit(create_thread_cmd("create", "t"))?;
        sink.decide_and_commit(dispatch_cmd("start", "t", "message"))?;
        seed_pending(&kernel, kind)?;
        let commit = sink.decide_and_commit(cmd(
            "task-cancel:spoof",
            "t",
            "run.interrupt",
            json!({"runId":"run:start","taskId":"spoof","reason":"spoof"}),
        ))?;
        if kind == "run_interrupt_request" {
            let item = commit
                .events
                .iter()
                .find(|e| e.event.payload["id"] == "pending")
                .ok_or("missing request")?;
            assert_eq!(item.event.payload["type"], kind);
            assert_eq!(item.event.payload["message"], "original");
            assert!(item.event.payload.get("interruptSource").is_none());
            assert!(result(&commit).is_err());
        } else {
            assert_eq!(result(&commit)?["interruptSource"], "user");
        }
        kernel.shutdown()?;
    }
    Ok(())
}

#[test]
fn recovery_marks_existing_result_as_system() -> TestResult {
    let dir = TempDb::new("system");
    let kernel = Arc::new(SqliteKernel::open(&dir.path())?);
    let sink = EventSink::new(Arc::clone(&kernel));
    sink.decide_and_commit(create_thread_cmd("create", "t"))?;
    sink.decide_and_commit(dispatch_cmd("start", "t", "message"))?;
    seed_pending(&kernel, "run_interrupt_result")?;
    assert_eq!(EventSink::recover_orphaned_runs(&kernel)?, 1);
    let source: String = kernel.read(|db| {
        Ok(db.query_row(
            "SELECT json_extract(payload_json,'$.interruptSource')
         FROM orchestration_v2_projection_turn_items WHERE turn_item_id='pending'",
            [],
            |row| row.get(0),
        )?)
    })?;
    assert_eq!(source, "system");
    kernel.shutdown()?;
    Ok(())
}
