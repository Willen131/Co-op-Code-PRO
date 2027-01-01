//! Encode RPC results and maintain per-stream ACK windows before the socket writer.
use super::*;
use crate::ws_rpc_window::{
    ConfigSnapshot, SerializedStreamWindow, encode_chunk_json,
    encode_exit_failure_json,
};
use coop_contracts::EffectExit;

// Only v1 events that replace an entire topic can supersede a pending frame.
// Deltas, unknown versions and malformed events all preserve FIFO order.
fn config_snapshot(chunk: &Value) -> Option<ConfigSnapshot> {
    if chunk["version"].as_u64() != Some(1) {
        return None;
    }
    let payload = &chunk["payload"];
    match chunk["type"].as_str()? {
        "snapshot"
            if chunk["config"]["providers"].is_array()
                && chunk["config"]["settings"].is_object() =>
        {
            Some(ConfigSnapshot::Full)
        }
        "providerStatuses" if payload["providers"].is_array() => Some(ConfigSnapshot::Providers),
        "settingsUpdated" if payload["settings"].is_object() => Some(ConfigSnapshot::Settings),
        "keybindingsUpdated"
            if payload["keybindings"].is_array() && payload["issues"].is_array() =>
        {
            Some(ConfigSnapshot::Keybindings)
        }
        "environmentThemesUpdated" if payload["themes"].is_array() => Some(ConfigSnapshot::Themes),
        "usageLimitSourcesUpdated" if payload["sources"].is_array() => {
            Some(ConfigSnapshot::UsageSources)
        }
        _ => None,
    }
}

pub(super) fn handle_live_stream_msg(
    writer: &mut WsSessionWriter,
    streams: &mut HashMap<String, StreamEntry>,
    key: &str,
    msg: LiveStreamMsg,
    frame_parts: bool,
) -> bool {
    let mut remove = false;
    let mut overflow_exit: Option<String> = None;
    if let Some(entry) = streams.get_mut(key) {
        match msg {
            LiveStreamMsg::Chunk(chunk) => {
                let snapshot = entry.is_config.then(|| config_snapshot(&chunk)).flatten();
                let encoded = writer.prepare_payload(chunk);
                let Some(wire_text) = encode_chunk_json(&entry.wire_id, encoded) else {
                    return false;
                };
                match entry.window.enqueue_frame(wire_text, snapshot) {
                    Ok(Some(ready)) => {
                        if !writer.send_raw_text(ready, frame_parts) {
                            return false;
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        overflow_exit = encode_exit_failure_json(&entry.wire_id, &err);
                        remove = true;
                    }
                }
            }
            LiveStreamMsg::End => {
                entry.ended = true;
                if entry.window.set_exit(EffectExit::success_void()).is_some() {
                    let Some(exit_json) = encode_exit_success_json(&entry.wire_id, None) else {
                        return false;
                    };
                    if !writer.send_raw_text(exit_json, frame_parts) {
                        return false;
                    }
                    remove = true;
                }
            }
        }
    }
    if remove {
        streams.remove(key);
    }
    if let Some(exit_json) = overflow_exit {
        return writer.send_raw_text(exit_json, frame_parts);
    }
    true
}

pub(super) fn send_outcome(
    writer: &mut WsSessionWriter,
    key: String,
    wire_id: Value,
    result: Result<WsRpcOutcome, GatewayError>,
    frame_parts: bool,
    streams: &mut HashMap<String, StreamEntry>,
    live_tx: &mpsc::Sender<(String, LiveStreamMsg)>,
) -> bool {
    match result {
        Err(err) => writer.send_exit_err(&wire_id, &err, frame_parts),
        Ok(WsRpcOutcome::Unary(val)) => writer.send_exit_ok(
            &wire_id,
            Some(writer.prepare_payload(val)),
            frame_parts,
        ),
        Ok(WsRpcOutcome::UnaryVoid) => writer.send_exit_ok(&wire_id, None, frame_parts),
        Ok(WsRpcOutcome::Stream {
            chunks,
            is_terminal,
        }) => enqueue_stream_response(
            writer,
            (key, wire_id),
            chunks,
            is_terminal,
            None,
            frame_parts,
            (streams, live_tx),
        ),
        Ok(WsRpcOutcome::LiveStream {
            initial_chunks,
            rx,
            is_terminal,
        }) => enqueue_stream_response(
            writer,
            (key, wire_id),
            initial_chunks,
            is_terminal,
            Some(rx),
            frame_parts,
            (streams, live_tx),
        ),
    }
}

fn enqueue_stream_response(
    writer: &mut WsSessionWriter,
    (key, wire_id): (String, Value),
    chunks: Vec<Value>,
    is_terminal: bool,
    live_rx: Option<mpsc::Receiver<Value>>,
    frame_parts: bool,
    (streams, live_tx): (
        &mut HashMap<String, StreamEntry>,
        &mpsc::Sender<(String, LiveStreamMsg)>,
    ),
) -> bool {
    if !streams.contains_key(&key) && streams.len() >= MAX_ACTIVE_STREAMS_PER_SOCKET {
        let err = GatewayError::RateLimited {
            reason: format!(
                "max active streams per socket ({MAX_ACTIVE_STREAMS_PER_SOCKET}) reached"
            ),
        };
        return writer.send_exit_err(&wire_id, &err, frame_parts);
    }
    // RPC completions no longer carry the method. subscribeServerConfig always
    // starts with a v1 ServerConfig snapshot, unlike thread and shell streams.
    let is_config = !is_terminal
        && live_rx.is_some()
        && chunks.first().and_then(config_snapshot) == Some(ConfigSnapshot::Full);
    let mut win = SerializedStreamWindow::new(is_terminal);
    for chunk in chunks {
        let snapshot = is_config.then(|| config_snapshot(&chunk)).flatten();
        let Some(wire_text) = encode_chunk_json(&wire_id, writer.prepare_payload(chunk))
        else {
            return false;
        };
        match win.enqueue_frame(wire_text, snapshot) {
            Ok(Some(ready)) => {
                if !writer.send_raw_text(ready, frame_parts) {
                    return false;
                }
            }
            Ok(None) => {}
            Err(err) => return writer.send_exit_err(&wire_id, &err, frame_parts),
        }
    }
    let Some(mut rx) = live_rx else {
        if win.set_exit(EffectExit::success_void()).is_some() {
            return writer.send_exit_ok(&wire_id, None, frame_parts);
        }
        streams.insert(
            key,
            StreamEntry {
                wire_id,
                window: win,
                is_config,
                is_live: false,
                ended: true,
                pump: None,
            },
        );
        return true;
    };
    let (forward_tx, forward_key) = (live_tx.clone(), key.clone());
    let pump = tokio::spawn(async move {
        while let Some(chunk) = rx.recv().await {
            if forward_tx
                .send((forward_key.clone(), LiveStreamMsg::Chunk(chunk)))
                .await
                .is_err()
            {
                return;
            }
        }
        let _ = forward_tx.send((forward_key, LiveStreamMsg::End)).await;
    });
    streams.insert(
        key,
        StreamEntry {
            wire_id,
            window: win,
            is_config,
            is_live: true,
            ended: false,
            pump: Some(pump),
        },
    );
    true
}
