use super::*;

#[test]
fn fragmented_events_and_late_replies_preserve_the_next_result() -> Result<(), String> {
    let router = ReplyRouter::default();
    let events = Inbox::default();
    {
        let rx1 = router.register(1)?;
        let _guard1 = PendingGuard {
            router: &router,
            id: 1,
        };
        let timed_out = receive_reply(&rx1, "Page.reload", Instant::now(), Duration::ZERO);
        assert!(matches!(timed_out, Err(e) if e.contains("timed out")));
    }
    assert_eq!(router.pending_len(), 0);

    let rx2 = router.register(2)?;
    let _guard2 = PendingGuard {
        router: &router,
        id: 2,
    };
    let stream = b"{\"id\":1,\"result\":{}}\0{\"method\":\"Page.loadEventFired\"}\0{\"id\":2,\"result\":{\"ok\":true}}\0";
    read_messages(BufReader::with_capacity(3, &stream[..]), &router, &events)
        .map_err(|e| e.to_string())?;
    let reply = receive_reply(&rx2, "Page.navigate", Instant::now(), TIMEOUT)?;
    assert_eq!(reply, json!({"ok":true}));
    let inbox = events.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(inbox.items[0].1["method"], "Page.loadEventFired");
    Ok(())
}

#[test]
fn fifty_timed_out_calls_followed_by_late_replies_never_block_reader() -> Result<(), String> {
    let router = ReplyRouter::default();
    let events = Inbox::default();
    let mut stream = Vec::new();
    for id in 1..=50u64 {
        let rx = router.register(id)?;
        let _guard = PendingGuard {
            router: &router,
            id,
        };
        let res = receive_reply(&rx, "Runtime.evaluate", Instant::now(), Duration::ZERO);
        assert!(matches!(res, Err(e) if e.contains("timed out")));
        stream.extend_from_slice(format!("{{\"id\":{id},\"result\":{{\"late\":{id}}}}}\0").as_bytes());
    }
    assert_eq!(router.pending_len(), 0);

    let rx51 = router.register(51)?;
    let _guard51 = PendingGuard {
        router: &router,
        id: 51,
    };
    stream.extend_from_slice(b"{\"id\":51,\"result\":{\"live\":true}}\0");
    read_messages(BufReader::new(&stream[..]), &router, &events).map_err(|e| e.to_string())?;
    let reply = receive_reply(&rx51, "Page.navigate", Instant::now(), TIMEOUT)?;
    assert_eq!(reply, json!({"live":true}));
    assert_eq!(router.pending_len(), 0);
    Ok(())
}

#[test]
fn protocol_errors_and_truncated_frames_are_distinct() -> Result<(), String> {
    let router = ReplyRouter::default();
    let rx3 = router.register(3)?;
    let _guard3 = PendingGuard {
        router: &router,
        id: 3,
    };
    let stream = b"{\"id\":3,\"error\":{\"message\":\"No target\"}}\0{\"id\":4}";
    let result = read_messages(&stream[..], &router, &Inbox::default());
    assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidData));
    let reply = receive_reply(&rx3, "Target.attachToTarget", Instant::now(), Duration::ZERO);
    assert!(matches!(reply, Err(e) if e.contains("No target")));
    Ok(())
}

#[test]
fn event_backlog_evicts_oldest_by_count_and_bytes() {
    let mut events = Events::default();
    for id in 0..=MAX_EVENTS {
        events.push(1, json!(id));
    }
    assert_eq!(events.items.len(), MAX_EVENTS);
    assert_eq!(events.items[0].1, 1);
    events.push(MAX_EVENT_BYTES, json!("large"));
    assert_eq!(events.items.len(), 1);
    assert_eq!(events.items[0].1, "large");
}
