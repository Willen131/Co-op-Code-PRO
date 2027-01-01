use bytes::Bytes;
use coop_pty::{
    BoundedTerminalHistory, DEFAULT_HISTORY_BYTE_LIMIT, DEFAULT_HISTORY_LINE_LIMIT,
    EVENT_OVERHEAD_BYTES, MAX_PENDING_BYTES, MAX_PENDING_CHUNKS, MAX_QUEUE_BYTES,
    OutputBatchQueue, OutputFlowWindow, QueuePushResult, QueuedOutputEvent, VtHistorySanitizer,
    sanitize_vt_history_chunk,
};

#[test]
fn output_flow_window_blocks_at_8_chunks_and_64kib_and_recovers_only_on_ack() {
    assert_eq!(MAX_PENDING_CHUNKS, 8);
    assert_eq!(MAX_PENDING_BYTES, 64 * 1024);
    assert_eq!(EVENT_OVERHEAD_BYTES, 128);

    // 1. Chunk-count cap: 8 tiny chunks fill the window; resumes only on ack_one().
    let mut win = OutputFlowWindow::new();
    for i in 0..7 {
        assert!(win.can_emit(), "window should be open before chunk {i}");
        assert!(win.record_sent(64), "chunk {i} should leave window open");
        assert_eq!(win.pending_chunks(), i + 1);
    }
    assert!(!win.record_sent(64), "8th chunk must close the window");
    assert!(win.is_full());
    assert!(!win.can_emit());
    assert_eq!(win.pending_chunks(), MAX_PENDING_CHUNKS);

    // Acking one transitions full -> open and restores capacity to 7 in-flight chunks.
    assert!(win.ack_one(), "ack_one must signal full -> open transition");
    assert!(win.can_emit());
    assert_eq!(win.pending_chunks(), MAX_PENDING_CHUNKS - 1);
    assert!(!win.ack_one(), "subsequent ack while already open returns false");

    // 2. Byte-budget cap: 64 KiB closes the window well before 8 chunks.
    win.reset();
    let chunk_20k = 20 * 1024;
    for i in 0..3 {
        assert!(win.record_sent(chunk_20k), "20 KiB chunk {i} fits under 64 KiB");
    }
    assert_eq!(win.pending_chunks(), 3);
    assert!(!win.record_sent(chunk_20k), "4th 20 KiB chunk exceeds 64 KiB");
    assert!(win.is_full());
    assert!(win.pending_chunks() < MAX_PENDING_CHUNKS);
    assert!(win.pending_bytes() >= MAX_PENDING_BYTES);
    assert!(win.ack_one(), "dropping below 64 KiB must reopen window");
    assert!(win.can_emit());

    // 3. Partial ack when remaining bytes still >= 64 KiB must keep window blocked.
    win.reset();
    assert!(win.record_sent(12 * 1024));
    assert!(!win.record_sent(68 * 1024));
    assert!(win.is_full());
    assert!(
        !win.ack_one(),
        "acking 12 KiB leaves 68 KiB + overhead >= 64 KiB, window must stay blocked"
    );
    assert!(win.is_full());
    assert!(win.ack_one(), "acking remaining 68 KiB must reopen window");
    assert!(win.can_emit());
    assert_eq!(win.pending_chunks(), 0);
    assert_eq!(win.pending_bytes(), 0);
}

#[test]
fn flood_over_12mib_enforces_backpressure_caps_history_and_strips_vt_queries() {
    const CHUNK_COUNT: usize = 1_024;
    const LINES_PER_CHUNK: usize = 6;
    const PAYLOAD_FILL_LEN: usize = 2_200;

    let mut window = OutputFlowWindow::new();
    let mut sanitizer = VtHistorySanitizer::new();
    let mut history = BoundedTerminalHistory::default();

    let filler = "A".repeat(PAYLOAD_FILL_LEN);
    let mut total_raw_bytes = 0usize;
    let mut total_stalls = 0usize;
    let mut total_acks = 0usize;
    let mut peak_pending_chunks = 0usize;

    for idx in 0..CHUNK_COUNT {
        let mut raw = Vec::with_capacity(14 * 1024);
        // Complete a split VT query started at the end of the previous even chunk.
        if idx % 2 == 1 {
            raw.extend_from_slice(if idx % 4 == 1 { b"6n" } else { b"c" });
        }
        for line in 0..LINES_PER_CHUNK {
            raw.extend_from_slice(
                format!(
                    "\x1b[32mchunk-{idx:04}-line-{line}\x1b[0m \x1b[c\x1b[>0c\x1b[6n\x1b]10;?\x07\x1b]52;c;?\x07\x1bZ {filler}\n"
                )
                .as_bytes(),
            );
        }
        // Start a split VT query across the chunk boundary on even chunks.
        if idx % 2 == 0 {
            raw.extend_from_slice(b"\x1b[");
        }
        total_raw_bytes += raw.len();

        while !window.can_emit() {
            total_stalls += 1;
            let reopened = window.ack_one();
            total_acks += 1;
            assert_eq!(reopened, window.can_emit());
        }
        assert!(window.pending_chunks() < MAX_PENDING_CHUNKS);
        let _ = window.record_sent(raw.len());
        peak_pending_chunks = peak_pending_chunks.max(window.pending_chunks());
        assert!(window.pending_chunks() <= MAX_PENDING_CHUNKS);

        let cleaned = sanitizer.push(&raw);
        history.append(&cleaned);

        assert!(
            history.byte_len() <= DEFAULT_HISTORY_BYTE_LIMIT,
            "history byte cap violated at chunk {idx}: {}",
            history.byte_len()
        );
        assert!(
            history.line_count() <= DEFAULT_HISTORY_LINE_LIMIT,
            "history line cap violated at chunk {idx}: {}",
            history.line_count()
        );
    }

    while window.pending_chunks() > 0 {
        let _ = window.ack_one();
        total_acks += 1;
    }

    assert!(
        total_raw_bytes > 12 * 1024 * 1024,
        "flood must exceed 12 MiB, got {total_raw_bytes}"
    );
    assert!(total_stalls > 100, "backpressure must engage repeatedly");
    assert_eq!(total_acks, CHUNK_COUNT);
    assert!(peak_pending_chunks <= MAX_PENDING_CHUNKS);
    assert_eq!(window.pending_chunks(), 0);
    assert_eq!(window.pending_bytes(), 0);
    assert!(window.can_emit());
    assert_eq!(sanitizer.pending_len(), 0);

    assert!(history.byte_len() <= DEFAULT_HISTORY_BYTE_LIMIT);
    assert!(history.line_count() <= DEFAULT_HISTORY_LINE_LIMIT);
    assert!(history.line_count() > 0);

    let snapshot = history.snapshot_lossy_string();
    assert!(
        snapshot.contains("chunk-1023-line-5"),
        "latest tail output must be retained in bounded history"
    );
    assert!(
        !snapshot.contains("chunk-0000-line-0"),
        "oldest head output must be evicted past 8 MiB / 5000 lines"
    );
    assert!(
        snapshot.contains("\x1b[32m"),
        "benign SGR color escapes must be preserved"
    );
    for forbidden in ["\x1b[c", "\x1b[>0c", "\x1b[6n", "\x1b]10;?", "\x1b]52;", "\x1bZ"] {
        assert!(
            !snapshot.contains(forbidden),
            "dangerous VT query {forbidden:?} leaked into scrollback history"
        );
    }

    let direct = sanitize_vt_history_chunk(b"pre\x1b[c\x1b[6n\x1b[31mred\x1b[0mpost");
    assert_eq!(direct, b"pre\x1b[31mred\x1b[0mpost");
}

#[test]
fn flood_14mib_long_lines_enforces_8mib_byte_cap_and_batch_queue_overflow() {
    // 450 lines * ~32 KiB = > 14 MiB, well under the 5000-line cap so the 8 MiB byte cap binds.
    let mut history = BoundedTerminalHistory::default();
    let mut sanitizer = VtHistorySanitizer::new();
    let pad = "B".repeat(32 * 1024);
    let mut total_in = 0usize;

    for i in 0..450 {
        let chunk = format!("long-{i:04}-\x1b[c\x1b[6n-{pad}\n");
        total_in += chunk.len();
        let cleaned = sanitizer.push(chunk.as_bytes());
        history.append(&cleaned);
        assert!(history.byte_len() <= DEFAULT_HISTORY_BYTE_LIMIT);
        assert!(history.line_count() <= DEFAULT_HISTORY_LINE_LIMIT);
    }

    assert!(total_in > 14 * 1024 * 1024);
    assert!(history.byte_len() <= DEFAULT_HISTORY_BYTE_LIMIT);
    assert!(history.byte_len() > 7 * 1024 * 1024);
    assert!(history.line_count() < 450);

    let snap = history.snapshot_lossy_string();
    assert!(snap.contains("long-0449-"));
    assert!(!snap.contains("long-0000-"));
    assert!(!snap.contains("\x1b[c"));
    assert!(!snap.contains("\x1b[6n"));

    // Verify OutputBatchQueue coalesces <= 64 KiB batches and trips Overflowed past 8 MiB.
    let mut queue = OutputBatchQueue::new();
    for _ in 0..8 {
        let res = queue.push(QueuedOutputEvent::Output(Bytes::from(vec![b'z'; 16 * 1024])));
        assert!(matches!(res, QueuePushResult::Enqueued { .. }));
    }
    let first_batch = queue.drain_batch();
    assert!(first_batch.is_some());
    let first_batch_bytes: usize = first_batch
        .iter()
        .flatten()
        .map(|ev| ev.payload_len() + EVENT_OVERHEAD_BYTES)
        .sum();
    assert!(first_batch_bytes <= MAX_PENDING_BYTES);
    queue.clear();

    let mut overflowed = false;
    let slice = Bytes::from(vec![b'q'; 64 * 1024]);
    for _ in 0..((MAX_QUEUE_BYTES / (64 * 1024)) + 4) {
        if queue.push(QueuedOutputEvent::Output(slice.clone())) == QueuePushResult::Overflowed {
            overflowed = true;
            break;
        }
    }
    assert!(overflowed, "slow subscriber queue must overflow past 8 MiB");
    assert!(queue.is_empty());
    assert_eq!(queue.queued_bytes(), 0);
}
