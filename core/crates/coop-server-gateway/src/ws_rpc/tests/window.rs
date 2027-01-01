use coop_contracts::decode_with_id_table;
use coop_contracts::generated::ws_methods::ALL_WS_METHODS;
use serde_json::{Value, json};

use super::{
    ConfigSnapshot, MAX_PENDING_STREAM_BYTES, SerializedStreamWindow, WS_OUTPUT_WINDOW_MAX_CHUNKS,
    apply_record_id_table, is_known_ws_method,
};

fn full_window() -> Result<SerializedStreamWindow, crate::GatewayError> {
    let mut win = SerializedStreamWindow::new(false);
    for _ in 0..WS_OUTPUT_WINDOW_MAX_CHUNKS {
        assert!(win.enqueue_frame("{}".into(), None)?.is_some());
    }
    Ok(win)
}

#[test]
fn pending_snapshots_keep_latest_position_and_exit_follows_last_ack()
-> Result<(), crate::GatewayError> {
    use ConfigSnapshot::{Full, Providers, Themes};
    let mut win = full_window()?;
    for (frame, topic) in [
        ("old", Some(Providers)),
        ("config", Some(Full)),
        ("themes", Some(Themes)),
        ("base", Some(Providers)),
        ("delta", None),
        ("delta", None),
        ("stale", Some(Providers)),
        ("latest", Some(Providers)),
    ] {
        assert!(win.enqueue_frame(frame.into(), topic)?.is_none());
    }
    assert!(win.set_exit(super::EffectExit::success_void()).is_none());
    let expected = ["config", "themes", "base", "delta", "delta", "latest"];
    assert_eq!(
        win.pending_bytes,
        expected.iter().map(|s| s.len()).sum::<usize>()
    );
    for frame in expected {
        let (ready, exit) = win.on_ack();
        assert_eq!(ready, [frame]);
        assert_eq!(exit.is_some(), frame == "latest");
    }
    assert!(win.is_finished());
    assert_eq!(win.pending_bytes, 0);
    assert!(win.on_ack().1.is_none());
    Ok(())
}

#[test]
fn replacement_accounts_for_retained_bytes_and_rejects_overflow_atomically()
-> Result<(), crate::GatewayError> {
    let mut win = full_window()?;
    let topic = Some(ConfigSnapshot::Providers);
    win.enqueue_frame("a".into(), None)?;
    win.enqueue_frame("old".into(), topic)?;
    win.enqueue_frame("x".repeat(MAX_PENDING_STREAM_BYTES - 1), topic)?;
    assert_eq!(win.pending_bytes, MAX_PENDING_STREAM_BYTES);
    assert!(matches!(
        win.enqueue_frame("y".repeat(MAX_PENDING_STREAM_BYTES), topic),
        Err(crate::GatewayError::PayloadTooLarge { .. })
    ));
    assert_eq!(win.pending_bytes, MAX_PENDING_STREAM_BYTES);
    assert!(win.enqueue_frame("b".into(), None).is_err());
    assert_eq!(win.on_ack().0, ["a"]);
    let (frames, _) = win.on_ack();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].len(), MAX_PENDING_STREAM_BYTES - 1);
    assert!(frames[0].starts_with('x'));
    assert_eq!(win.pending_bytes, 0);
    Ok(())
}

#[test]
fn void_success_has_an_explicit_value() -> Result<(), Box<dyn std::error::Error>> {
    let text = super::encode_exit_success_json(&json!(5), None).ok_or("missing exit")?;
    let frame: Value = serde_json::from_str(&text)?;
    assert_eq!(
        frame,
        json!({"_tag":"Exit","requestId":5,"exit":{"_tag":"Success","value":null}})
    );
    Ok(())
}

#[test]
fn ws_methods_are_sorted_and_stream_queue_is_byte_capped() {
    assert!(ALL_WS_METHODS.is_sorted());
    for method in ALL_WS_METHODS {
        assert!(is_known_ws_method(method));
    }
    let mut win = SerializedStreamWindow::new(false);
    for _ in 0..WS_OUTPUT_WINDOW_MAX_CHUNKS {
        assert!(
            win.enqueue_frame("{}".into(), None)
                .ok()
                .flatten()
                .is_some()
        );
    }
    let big = "x".repeat(MAX_PENDING_STREAM_BYTES + 1);
    assert!(win.enqueue_frame(big, None).is_err());
}

#[test]
fn interns_thread_stream_snapshot_and_bounded_snapshot_projection()
-> Result<(), Box<dyn std::error::Error>> {
    for kind in ["snapshot", "bounded-snapshot"] {
        let raw = json!({
            "kind": kind,
            "snapshotSequence": 42,
            "idTable": true,
            "projection": {
                "thread": { "id": "t_1", "projectId": "p_1" },
                "turnItems": [
                    { "id": "ti_1", "threadId": "t_1", "projectId": "p_1" }
                ]
            }
        });
        let mut encoded = apply_record_id_table(&raw);
        assert!(encoded.get("ids").and_then(Value::as_array).is_some());
        assert!(encoded["projection"]["thread"]["id"].is_number());
        assert!(encoded["projection"]["turnItems"][0]["threadId"].is_number());
        decode_with_id_table(&mut encoded, Some("projection"))?;
        assert_eq!(encoded["projection"]["thread"]["id"], "t_1");
        assert_eq!(encoded["projection"]["turnItems"][0]["projectId"], "p_1");
    }
    Ok(())
}
