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

#[test]
fn output_hub_tracks_only_the_latest_visible_line_and_never_echoes_it() {
    use coop_server_runtime::output_hub::CommandWait;
    let hub = CommandOutputHub::new();
    let key = CommandOutputKey::new("t", "cmd");
    let keys = ["cmd".to_owned()].into();
    let activity = || hub.activity("t", &keys);
    let send = |text: &str| hub.push_delta(key.clone(), text, Instant::now());

    send("\r\n \t\x1b[2K\x1b]0;secret .cargo-lock\x07");
    assert_eq!(activity(), Default::default());
    send("⌛\x1b[1;");
    send("36mBlocking\x1b[0m wait");
    send("ing for fi");
    assert_eq!(activity().waiting, None);
    send("le lock on build directory TOKEN=secret\n");
    let quiet = activity();
    assert!(quiet.last_output_ms.is_some());
    assert_eq!(quiet.waiting, Some(CommandWait::BuildLock));
    assert!(CommandWait::BuildLock.detail().len() <= 200);
    assert!(!format!("{quiet:?}").contains("secret"));
    send("\x1b[");
    send("2K\r\t \x1b]8;;https://example.com/");
    send("secret\x1b");
    send("\\\n");
    assert_eq!(activity(), quiet);
    send("C");
    assert_eq!(activity().waiting, None);
    send("ompiling\rWaiting for file lock\rFinished\n\n");
    assert_eq!(activity().waiting, None);
    send(&format!(
        "{}target/.cargo-lock{}",
        "界".repeat(105),
        "🚲".repeat(156)
    ));
    assert_eq!(activity().waiting, Some(CommandWait::BuildLock));
    send("\r✅");
    assert_eq!(activity().waiting, None);
}

#[test]
fn output_hub_activity_is_bounded_independently_of_tails_and_scoped_to_active_items() {
    use coop_server_runtime::output_hub::{CommandWait, MAX_ACTIVE_COMMANDS, MAX_LIVE_COMMANDS};
    let hub = CommandOutputHub::new();
    let now = Instant::now();
    let key = CommandOutputKey::new("thread", "cmd");
    let keys = ["cmd".to_owned()].into();
    hub.push_delta(key.clone(), "waiting for file lock\n", now);
    for index in 0..MAX_LIVE_COMMANDS {
        hub.push_delta(
            CommandOutputKey::new("thread", format!("other{index}")),
            "ok",
            now,
        );
    }
    assert!(hub.snapshot(&key).is_none());
    assert_eq!(
        hub.activity("thread", &keys).waiting,
        Some(CommandWait::BuildLock)
    );
    assert_eq!(hub.activity("other", &keys), Default::default());
    assert_eq!(
        hub.activity("thread", &["other0".into()].into()).waiting,
        None
    );
    for index in MAX_LIVE_COMMANDS..MAX_ACTIVE_COMMANDS {
        hub.push_delta(
            CommandOutputKey::new("thread", format!("other{index}")),
            "ok",
            now,
        );
    }
    assert_eq!(hub.activity("thread", &keys), Default::default());
    hub.push_delta(key.clone(), ".cargo-lock", now);
    hub.mark_finished(key, None);
    assert_eq!(hub.activity("thread", &keys), Default::default());
}
