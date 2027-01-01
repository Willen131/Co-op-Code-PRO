use super::*;
use crate::http_routes::shell_response;
use std::collections::BTreeMap;

#[test]
fn equal_cursor_from_another_history_or_an_old_client_requires_snapshot() -> TestResult {
    let f = Fixture::new()?;
    let high = f.live.shell.current_sequence();
    for method in [THREAD, SHELL] {
        for id in [None, Some("foreign")] {
            let mut request =
                json!({"threadId":"thr-1","afterSequence":high,"requestCompletionMarker":true});
            if let Some(id) = id {
                request["eventLogId"] = json!(id);
            }
            let (frames, _) = f.stream(method, request)?;
            assert_eq!(frames[0]["kind"], "snapshot");
            let snap = if method == THREAD {
                &frames[0]
            } else {
                &frames[0]["snapshot"]
            };
            assert_eq!(snap["eventLogId"], f.log_id);
            assert_eq!(frames[1], f.marker(high));
        }
    }
    let mut req = f.resume(high + 1);
    req["httpSnapshotFallback"] = json!(true);
    let WsRpcOutcome::Stream { chunks, .. } = f.dispatch(SHELL, req)? else {
        return Err("expected finite fallback".into());
    };
    assert_eq!(chunks, [json!({"kind":"snapshot-required"})]);
    assert_eq!(
        f.live.shell.archived_shell_snapshot()?["eventLogId"],
        f.log_id
    );
    Ok(())
}

#[test]
fn shell_http_and_socket_agree_on_short_gaps_and_reject_rotated_ids() -> TestResult {
    let f = Fixture::new()?;
    let old = f.live.shell.current_sequence();
    let mut query = BTreeMap::from([("resumeFrom".into(), old.to_string())]);
    let db = &f.live.sqlite;
    assert_eq!(shell_response(db, &query)?["eventLogId"], f.log_id);
    query.insert("eventLogId".into(), f.log_id.clone());
    assert_eq!(shell_response(db, &query)?, json!({"resumable":true}));
    let high = f.create("next")?;
    assert_eq!(shell_response(db, &query)?, json!({"resumable":true}));
    let (frames, _) = f.stream(SHELL, f.resume(old))?;
    assert_eq!(frames[0]["thread"]["id"], "next");
    assert_eq!(frames[1], f.marker(high));
    query.insert("resumeFrom".into(), high.to_string());
    let rotate = || {
        db.submit_write(|tx| {
            tx.execute(
                "UPDATE orchestration_event_log_identity SET event_log_id=lower(hex(randomblob(16)))",
                [],
            )?;
            Ok(())
        })
    };
    let result = resume::identified_snapshot(db, || {
        rotate().map_err(resume::internal)?;
        Ok(json!({}))
    });
    assert!(matches!(
        result,
        Err(GatewayError::ServiceUnavailable { .. })
    ));
    let snap = shell_response(db, &query)?;
    assert_ne!(snap["eventLogId"], f.log_id);
    assert_eq!(snap["snapshotSequence"], high);
    for method in [THREAD, SHELL] {
        let (frames, _) = f.stream(method, f.resume(high))?;
        assert_eq!(frames[0]["kind"], "snapshot");
        assert_eq!(frames[1]["eventLogId"], snap["eventLogId"]);
        assert_eq!(frames[1]["sequence"], high);
    }
    Ok(())
}

#[test]
fn shell_coalesces_changed_aggregates_in_order_and_replays_tombstones() -> TestResult {
    let f = Fixture::new()?;
    let old = f.live.shell.current_sequence();
    let store = &f.live.shell;
    store.mutate_project(&json!({
        "type":"project.create","projectId":"extra","title":"first","workspaceRoot":"root"
    }))?;
    let created = f.create("second")?;
    store.mutate_project(&json!({"type":"project.update","projectId":"extra","title":"last"}))?;
    let changed = store.current_sequence();
    let (frames, _) = f.stream(SHELL, f.resume(old))?;
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["sequence"], created);
    assert_eq!(frames[0]["thread"]["id"], "second");
    assert_eq!(frames[1]["project"]["title"], "last");
    assert_eq!(frames[1]["sequence"], changed);
    assert_eq!(frames[2], f.marker(changed));
    let cold = ShellStore::new(Arc::clone(&f.live.sqlite), f._home.0.clone());
    assert_eq!(
        shell_resume::replay(&cold, old, &f.log_id, shell_resume::Omissions::default())?
            .ok_or("cold replay")?
            .1,
        frames
    );
    store.dispatch_command(
        &json!({"type":"thread.delete","commandId":"del-second","threadId":"second"}),
    )?;
    store.mutate_project(&json!({"type":"project.delete","projectId":"extra"}))?;
    let (removed, _) = f.stream(SHELL, f.resume(changed))?;
    assert_eq!(removed[0]["kind"], "thread.removed");
    assert_eq!(removed[0]["threadId"], "second");
    assert_eq!(removed[1]["kind"], "project.removed");
    assert_eq!(removed[1]["projectId"], "extra");
    assert_eq!(removed[2], f.marker(store.current_sequence()));
    Ok(())
}

#[test]
fn thread_replays_at_most_128_rows_and_never_emits_a_partial_batch() -> TestResult {
    let f = Fixture::new()?;
    let old = f.live.shell.current_sequence();
    let visit = make_ev(
        "thread.visited",
        json!({"visitedAt":"2026-12-01T00:00:00Z"}),
    );
    let high = f.publish("visits", vec![visit.clone(); 128])?;
    let (frames, _) = f.stream(THREAD, f.resume(old))?;
    assert_eq!(frames.len(), 129);
    for (seq, frame) in (old + 1..=high).zip(&frames) {
        assert_eq!(frame["sequence"], seq);
        assert_eq!(frame["event"]["type"], "thread.visit-recorded");
        assert_eq!(
            frame["event"]["payload"]["lastVisitedAt"],
            "2026-12-01T00:00:00Z"
        );
    }
    assert_eq!(frames[128], f.marker(high));
    let end = f.publish("one-more", vec![visit])?;
    let (frames, _) = f.stream(THREAD, f.resume(old))?;
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["kind"], "snapshot");
    assert_eq!(frames[1], f.marker(end));
    Ok(())
}

#[test]
fn thread_enforces_raw_and_projected_byte_limits_independently() -> TestResult {
    let f = Fixture::new()?;
    let old = f.live.shell.current_sequence();
    let size = 1024 * 1024;
    // A visit shrinks to one timestamp on the wire.
    let visit = make_ev(
        "thread.visited",
        json!({"visitedAt":"2026-12-01T00:00:00Z","extra":"z".repeat(size)}),
    );
    let cursor = f.publish("raw", vec![visit])?;
    let (frames, _) = f.stream(THREAD, f.resume(old))?;
    assert_eq!(frames[0]["kind"], "snapshot");
    assert_eq!(frames[1], f.marker(cursor));
    // Raw bytes fit, but the projected event plus its envelope does not.
    let mut body =
        json!({"id":"big","threadId":"thr-1","role":"assistant","text":"","streaming":false});
    body["text"] = json!("x".repeat(size - body.to_string().len() - 1));
    assert_eq!(body.to_string().len(), size - 1);
    let high = f.publish("wire", vec![make_ev("message.updated", body)])?;
    let (frames, _) = f.stream(THREAD, f.resume(cursor))?;
    assert_eq!(frames[0]["kind"], "snapshot");
    assert_eq!(frames[1], f.marker(high));
    Ok(())
}

#[test]
fn an_unknown_event_cannot_advance_a_held_projection() -> TestResult {
    let f = Fixture::new()?;
    let old = f.live.shell.current_sequence();
    let high = f.publish(
        "future",
        vec![make_ev(
            "thread.visited",
            json!({"visitedAt":"2026-12-01T00:00:00Z"}),
        )],
    )?;
    f.live.sqlite.submit_write(move |tx| {
        assert_eq!(tx.execute(
            "UPDATE orchestration_events SET event_type='thread.future-event' WHERE sequence=?1",
            [high],
        )?, 1);
        Ok(())
    })?;
    let (frames, _) = f.stream(THREAD, f.resume(old))?;
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["kind"], "snapshot");
    assert_eq!(frames[1], f.marker(high));
    Ok(())
}

#[test]
fn incomplete_patches_create_and_malformed_rows_fall_back_to_snapshots() -> TestResult {
    let f = Fixture::new()?;
    let old = f.live.shell.current_sequence();
    let (created, _) = f.stream(THREAD, f.resume(0))?;
    assert_eq!(created[0]["kind"], "snapshot");
    let high = f.publish(
        "patches",
        vec![
            make_ev("thread.metadata-updated", json!({"title":"first"})),
            make_ev("thread.metadata-updated", json!({"title":"final"})),
        ],
    )?;
    let (frames, _) = f.stream(THREAD, f.resume(old))?;
    assert_eq!(frames[0]["kind"], "snapshot");
    assert_eq!(frames[0]["projection"]["thread"]["title"], "final");
    f.live.sqlite.submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_events SET metadata_json='{}' WHERE sequence=?1",
            [high],
        )?;
        Ok(())
    })?;
    let (frames, _) = f.stream(THREAD, f.resume(high - 1))?;
    assert_eq!(frames[0]["kind"], "snapshot");
    assert_eq!(frames[1], f.marker(high));
    Ok(())
}

#[test]
fn only_a_complete_hot_change_log_can_bridge_pruned_shell_events() -> TestResult {
    let f = Fixture::new()?;
    let old = f.live.shell.current_sequence();
    let high = f.create("later")?;
    f.live.sqlite.submit_write(move |tx| {
        tx.execute(
            "DELETE FROM orchestration_events WHERE sequence<=?1",
            [high],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO orchestration_v2_projection_metadata
             VALUES ('event-log-deleted-through',1,?1,'2026-12-01T00:00:00Z')",
            [high],
        )?;
        Ok(())
    })?;
    let (frames, _) = f.stream(SHELL, f.resume(old))?;
    assert_eq!(frames[0]["thread"]["id"], "later");
    assert_eq!(frames[1], f.marker(high));
    let cold = ShellStore::new(Arc::clone(&f.live.sqlite), f._home.0.clone());
    assert!(
        shell_resume::replay(&cold, old, &f.log_id, shell_resume::Omissions::default())?.is_none()
    );
    let query = BTreeMap::from([
        ("resumeFrom".into(), old.to_string()),
        ("eventLogId".into(), f.log_id.clone()),
    ]);
    let snapshot = shell_response(&f.live.sqlite, &query)?;
    assert_eq!(snapshot["snapshotSequence"], high);
    assert_eq!(snapshot["eventLogId"], f.log_id);
    Ok(())
}

#[test]
fn replay_preserves_wire_projection_and_rejects_fork_replacement() -> TestResult {
    let f = Fixture::new()?;
    let old = f.live.shell.current_sequence();
    let (initial, mut rx) = f.stream(THREAD, f.resume(old))?;
    assert_eq!(initial, [f.marker(old)]);
    let item = make_ev(
        "turn-item.updated",
        json!({
            "id":"cmd","threadId":"thr-1","ordinal":1,"type":"command_execution",
            "status":"completed","command":"build","output":"private body"
        }),
    );
    let high = f.publish("output", vec![item])?;
    let live = f.recv(&mut rx)?;
    let (frames, _) = f.stream(THREAD, f.resume(old))?;
    assert_eq!(frames[0], live);
    assert!(!frames[0].to_string().contains("private body"));
    assert_eq!(frames[1], f.marker(high));
    let latest = f.publish(
        "fork",
        vec![make_ev(
            "thread.metadata-updated",
            json!({"forkHistoryAttachmentIds":[]}),
        )],
    )?;
    f.live.sqlite.submit_write(move |tx| {
        tx.execute("UPDATE orchestration_events SET metadata_json=json_set(metadata_json,'$.id',?1) WHERE sequence=?2",
            (r#"["fork","history"]"#,latest))?;
        Ok(())
    })?;
    let (frames, _) = f.stream(THREAD, f.resume(high))?;
    assert_eq!(frames[0]["kind"], "snapshot");
    assert_eq!(frames[1], f.marker(latest));
    Ok(())
}
