use std::time::{Duration, Instant};

use coop_server_runtime::{
    COMMAND_OUTPUT_OVERFLOW_BYTES, CommandOutputFrameKind, CommandOutputHub, CommandOutputKey,
    MAX_FINISHED_COMMANDS, TERMINAL_OUTPUT_TAIL_BYTES,
};

#[test]
fn output_hub_coalesces_100ms_batches_switches_to_replace_on_overflow_and_finishes()
-> Result<(), Box<dyn std::error::Error>> {
    let hub = CommandOutputHub::with_intervals(
        Duration::from_millis(100),
        Duration::from_millis(500),
    );
    let key = CommandOutputKey::new("thr-1", "cmd-1");
    let t0 = Instant::now();
    let mut sub = hub.subscribe(key.clone(), t0);

    // First delta arrives: no previous send, so immediate flush on first frame.
    hub.push_delta(key.clone(), "line 1\n", t0);
    let f1 = sub.try_recv().ok_or("expected initial append frame")?;
    assert_eq!(f1.kind, CommandOutputFrameKind::Append);
    assert_eq!(f1.text, "line 1\n");
    assert!(f1.running);

    // Deltas within 100ms are coalesced without emitting prematurely.
    hub.push_delta(key.clone(), "line 2\n", t0 + Duration::from_millis(30));
    hub.push_delta(key.clone(), "line 3\n", t0 + Duration::from_millis(60));
    assert!(sub.try_recv().is_none());

    // After 100ms elapses, coalesced append frame flushes.
    hub.flush_due(t0 + Duration::from_millis(110), false);
    let f2 = sub.try_recv().ok_or("expected coalesced append frame")?;
    assert_eq!(f2.kind, CommandOutputFrameKind::Append);
    assert_eq!(f2.text, "line 2\nline 3\n");
    assert!(f2.running);

    // Overflow (>16 KiB) switches subscriber to Replace frame throttled to 500ms.
    let big_chunk = "x".repeat(COMMAND_OUTPUT_OVERFLOW_BYTES + 128);
    hub.push_delta(key.clone(), &big_chunk, t0 + Duration::from_millis(150));
    assert!(sub.try_recv().is_none());
    hub.flush_due(t0 + Duration::from_millis(300), false);
    assert!(sub.try_recv().is_none());
    hub.flush_due(t0 + Duration::from_millis(650), false);
    let f3 = sub.try_recv().ok_or("expected overflow replace frame")?;
    assert_eq!(f3.kind, CommandOutputFrameKind::Replace);
    assert!(f3.text.contains("line 3\n"));
    assert!(f3.running);

    // Marking finished emits terminal running=false frame and moves tail to finished LRU.
    hub.push_delta(key.clone(), "done\n", t0 + Duration::from_millis(660));
    hub.mark_finished(key.clone(), None);
    let f4 = sub.try_recv().ok_or("expected terminal frame")?;
    assert!(!f4.running);
    assert_eq!(f4.text, "done\n");

    let snap = hub.snapshot(&key).ok_or("expected finished snapshot")?;
    assert!(!snap.running);
    assert!(snap.text.ends_with("done\n"));

    // Verify 64 KiB tail truncation and 16-entry finished LRU bound.
    let huge_key = CommandOutputKey::new("thr-huge", "cmd-huge");
    let huge = format!("{}\n{}", "a".repeat(TERMINAL_OUTPUT_TAIL_BYTES), "tail-end\n");
    hub.push_delta(huge_key.clone(), &huge, t0);
    let huge_snap = hub.snapshot(&huge_key).ok_or("expected huge snapshot")?;
    assert!(huge_snap.truncated);
    assert!(huge_snap.text.len() <= TERMINAL_OUTPUT_TAIL_BYTES);
    assert!(huge_snap.text.ends_with("tail-end\n"));

    for i in 0..(MAX_FINISHED_COMMANDS + 4) {
        hub.mark_finished(
            CommandOutputKey::new("thr-lru", format!("item-{i}")),
            Some("ok"),
        );
    }
    assert!(hub.snapshot(&CommandOutputKey::new("thr-lru", "item-0")).is_none());
    assert!(
        hub.snapshot(&CommandOutputKey::new(
            "thr-lru",
            format!("item-{}", MAX_FINISHED_COMMANDS + 3)
        ))
        .is_some()
    );
    Ok(())
}
