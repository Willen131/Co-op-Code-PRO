//! Recheck thread activity under the command writer before changing its visibility.
use super::*;

#[test]
fn automatic_settlement_rechecks_snapshot_and_respects_explicit_override() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create())?;
    store.sqlite.submit_write(|tx| {
        tx.execute("UPDATE orchestration_v2_projection_threads SET updated_at='2025-01-01T00:00:00.000Z', payload_json=json_set(payload_json,'$.updatedAt','2025-01-01T00:00:00.000Z') WHERE thread_id='t'", [])?;
        Ok(())
    })?;
    store.dispatch_command(&json!({"type":"thread.visit","threadId":"t","commandId":"read","visitedAt":"2025-01-01T00:00:00.000Z"}))?;
    let visited = &store.thread_projection("t")?["thread"];
    assert_eq!(visited["lastVisitedAt"], visited["updatedAt"]);
    let mut cmd = json!({"type":"thread.auto-settle","threadId":"t","commandId":"sweep",
        "snapshotAt":"2000-01-01T00:00:00.000Z","settledAt":"2025-12-01T01:00:00.000Z"});
    assert!(store.dispatch_command(&cmd).is_err());
    store.dispatch_command(
        &json!({"type":"thread.pin","commandId":"pin","threadId":"t","orderKey":"abc"}),
    )?;
    cmd["snapshotAt"] = json!("2099-01-01T00:00:00.000Z");
    let receipt = store.dispatch_command(&cmd)?;
    assert_eq!(store.dispatch_command(&cmd)?, receipt);
    let row = &store.thread_projection("t")?["thread"];
    assert_eq!(row["settledAt"], cmd["settledAt"]);
    assert!(row["pinnedAt"].is_null() && row["pinOrderKey"].is_null());
    store.dispatch_command(&json!({"type":"thread.unsettle","threadId":"t","commandId":"undo"}))?;
    cmd["commandId"] = json!("sweep-2");
    assert!(store.dispatch_command(&cmd).is_err());
    assert_eq!(
        store.thread_projection("t")?["thread"]["settledOverride"],
        "active"
    );
    Ok(())
}

#[test]
fn unread_rewinds_latest_completion_and_retires_expired_snooze_once() -> TestResult {
    let fixture = Fixture::new()?;
    let store = fixture.open()?;
    store.dispatch_command(&create())?;
    let unread = json!({"type":"thread.mark-unread","threadId":"t","commandId":"unread"});
    assert!(store.dispatch_command(&unread).is_err());
    store.dispatch_command(&message())?;
    assert!(store.dispatch_command(&unread).is_err());
    store.force_stop(&json!({"threadId":"t"}))?;
    store.sqlite.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET completed_at=?1,
            payload_json=json_set(payload_json,'$.completedAt',?1) WHERE thread_id='t'",
            ["2026-01-01T00:00:00.000Z"],
        )?;
        Ok(())
    })?;
    let expired = "2025-12-01T00:00:00.000Z";
    store.dispatch_command(
        &json!({"type":"thread.snooze","threadId":"t","commandId":"nap","snoozedUntil":expired}),
    )?;
    let mut rx = store.subscribe_thread("t");
    let first = store.dispatch_command(&unread)?;
    assert_eq!(store.dispatch_command(&unread)?, first);
    assert_eq!(rx.try_recv()?.event.event_type, "thread.marked-unread");
    assert!(rx.try_recv().is_err());
    drop(store);
    let reopened = fixture.open()?;
    let row = &reopened.thread_projection("t")?["thread"];
    assert_eq!(row["lastVisitedAt"], "2025-12-31T23:59:59.999Z");
    assert_eq!(row["lastSnoozeWakeAt"], expired);
    assert!(row["snoozedUntil"].is_null() && row["snoozedAt"].is_null());
    Ok(())
}
