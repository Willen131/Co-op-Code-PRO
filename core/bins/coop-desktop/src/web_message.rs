//! Bidirectional WebView2 WebMessage JSON dispatcher (invoke/send/raw -> reply/event)
//! Validates main-frame origin; routes window drag/min/max/close/fullscreen & IPC channels

use serde_json::{Value, json};

use crate::bridge_script::{
    INTERNAL_WINDOW_CLOSE_CMD, INTERNAL_WINDOW_DRAG_CMD, INTERNAL_WINDOW_GET_STATE_CMD,
    INTERNAL_WINDOW_MINIMIZE_CMD, INTERNAL_WINDOW_ROUTE_HASH_CMD,
    INTERNAL_WINDOW_SET_FULLSCREEN_CMD, INTERNAL_WINDOW_SET_ZOOM_CMD,
    INTERNAL_WINDOW_TOGGLE_MAX_CMD,
};
use crate::ipc_router::{DesktopIpcRouter, IpcSenderContext};
use crate::native_host::WorkerLane;
use crate::win32_dialogs;

pub struct InboundWebMessage {
    pub kind: String,
    pub id: Option<u64>,
    pub channel: Option<String>,
    pub cmd: Option<String>,
    pub payload: Value,
    pub args: Vec<Value>,
}

impl InboundWebMessage {
    pub fn parse(raw_json: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(raw_json)
            .map_err(|e| format!("invalid WebMessage JSON: {e}"))?;
        let Some(obj) = value.as_object() else {
            return Err(String::from("WebMessage payload must be a JSON object"));
        };
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let id = obj.get("id").and_then(Value::as_u64);
        let channel = obj.get("channel").and_then(Value::as_str).map(str::to_owned);
        let cmd = obj.get("cmd").and_then(Value::as_str).map(str::to_owned);
        let payload = obj.get("payload").cloned().unwrap_or(Value::Null);
        let args = obj
            .get("args")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(Self { kind, id, channel, cmd, payload, args })
    }
}

pub fn encode_reply_ok(id: u64, result: Value) -> String {
    serde_json::to_string(&json!({
        "kind": "reply",
        "id": id,
        "ok": true,
        "result": result,
    }))
    .unwrap_or_else(|_| format!(r#"{{"kind":"reply","id":{id},"ok":true,"result":null}}"#))
}

pub fn encode_reply_err(id: u64, error: &str) -> String {
    serde_json::to_string(&json!({
        "kind": "reply",
        "id": id,
        "ok": false,
        "error": error,
    }))
    .unwrap_or_else(|_| format!(r#"{{"kind":"reply","id":{id},"ok":false,"error":"ipc error"}}"#))
}

pub fn encode_event_message(channel: &str, payload: &Value) -> String {
    serde_json::to_string(&json!({
        "kind": "event",
        "channel": channel,
        "args": if channel == coop_contracts::generated::ipc_channels::CHAT_ZOOM_CHANGED_CHANNEL { payload.clone() } else { json!([payload]) },
    }))
    .unwrap_or_else(|_| String::from(r#"{"kind":"event","channel":"","args":[]}"#))
}

/// Dispatches one parsed WebView2 `WebMessageReceived` JSON payload and returns an optional
/// JSON reply string to send back via `coop_webview_post_message`.
pub fn dispatch_web_message(
    router: &DesktopIpcRouter,
    origin: &str,
    raw_json: &str,
    hwnd: usize,
    on_close_to_tray: &dyn Fn(),
) -> Option<String> {
    dispatch_with_mobile(router, origin, raw_json, hwnd, on_close_to_tray,
        |_, _| Err("mobile service unavailable"))
}

pub(crate) fn dispatch_with_mobile(
    router: &DesktopIpcRouter,
    origin: &str,
    raw_json: &str,
    hwnd: usize,
    on_close_to_tray: &dyn Fn(),
    submit: impl FnOnce(u64, Value) -> Result<(), &'static str>,
) -> Option<String> {
    dispatch_with_workers(router,origin,raw_json,hwnd,on_close_to_tray,submit,None)
}

type RemoteSubmit<'a> = &'a dyn Fn(WorkerLane, u64, &str, Value) -> Result<(), &'static str>;

fn off_sta_lane(router: &DesktopIpcRouter, channel: &str, payload: &Value) -> Option<WorkerLane> {
    use coop_contracts::generated::ipc_channels::*;
    if channel == PREVIEW_GET_CONFIG_CHANNEL
        && matches!(
            payload["action"].as_str(),
            Some("downloadSidecar" | "importOfflineBundle" | "retryPreflight" | "uninstallSidecar" | "hotSwapEngine")
        )
    {
        return Some(WorkerLane::Extension);
    }
    if crate::preview_ipc::supports(channel) && (payload["nativeSlot"] != true || router.cef_active()) {
        return Some(WorkerLane::Preview);
    }
    if matches!(
        channel,
        MANAGE_LOCAL_SKILLS_CHANNEL
            | GET_WSL_STATE_CHANNEL
            | SET_WSL_BACKEND_ENABLED_CHANNEL
            | SET_WSL_DISTRO_CHANNEL
            | SET_WSL_ONLY_CHANNEL
            | ENSURE_SSH_ENVIRONMENT_CHANNEL
            | DISCONNECT_SSH_ENVIRONMENT_CHANNEL
            | PORT_FORWARD_START_CHANNEL
            | PORT_FORWARD_STOP_CHANNEL
            | PORT_FORWARD_LIST_CHANNEL
            | PORT_FORWARD_SHARES_LOOPBACK_CHANNEL
            | FETCH_SSH_ENVIRONMENT_DESCRIPTOR_CHANNEL
            | FETCH_SSH_SESSION_STATE_CHANNEL
            | TEST_CHAT_BROWSER_PROXY_CHANNEL
            | DETECT_CHAT_BROWSER_PROXY_CHANNEL
            | CLEAR_CHAT_SITE_DATA_CHANNEL
            | BOOTSTRAP_SSH_BEARER_SESSION_CHANNEL
    ) {
        return Some(WorkerLane::Remote);
    }
    None
}

pub(crate) fn dispatch_with_workers(
    router: &DesktopIpcRouter,
    origin: &str,
    raw_json: &str,
    hwnd: usize,
    on_close_to_tray: &dyn Fn(),
    submit: impl FnOnce(u64, Value) -> Result<(), &'static str>,
    remote: Option<RemoteSubmit<'_>>,
) -> Option<String> {
    let msg = match InboundWebMessage::parse(raw_json) {
        Ok(m) => m,
        Err(err) => {
            tracing::warn!(%err, "dropping malformed WebView2 message");
            return None;
        }
    };
    let sender = IpcSenderContext::main_frame(origin);
    match msg.kind.as_str() {
        "resolve-drop-paths" => {
            let id = msg.id?;
            if let Err(err) = router.validate_router_sender(&sender) {
                return Some(encode_reply_err(id, &err.to_string()));
            }
            let paths = msg.payload.as_array().filter(|paths| paths.len() <= 256
                && paths.iter().all(|path| path.as_str().is_some_and(|s|
                    s.is_empty() || (s.len() <= 131072 && !s.contains('\0')
                        && std::path::Path::new(s).is_absolute()))));
            Some(match paths {
                Some(_) => encode_reply_ok(id, msg.payload),
                None => encode_reply_err(id, "No native file paths"),
            })
        }
        "invoke" => {
            let id = msg.id?;
            let Some(channel) = msg.channel.as_deref() else {
                return Some(encode_reply_err(id, "missing invoke channel"));
            };
            if channel == crate::ipc_router::MANAGE_MOBILE_ACCESS_CHANNEL {
                if let Err(err) = router.validate_router_sender(&sender) {
                    return Some(encode_reply_err(id, &err.to_string()));
                }
                return submit(id, msg.payload).err().map(|err| encode_reply_err(id, err));
            }
            if let Some(queue) = remote
                && let Some(lane) = off_sta_lane(router, channel, &msg.payload)
            {
                if let Err(err) = router.validate_router_sender(&sender) {
                    return Some(encode_reply_err(id, &err.to_string()));
                }
                return queue(lane, id, channel, msg.payload).err().map(|err| encode_reply_err(id, err));
            }
            match router.dispatch_invoke(&sender, channel, &msg.payload) {
                Ok(val) => Some(encode_reply_ok(id, val)),
                Err(err) => Some(encode_reply_err(id, &err.to_string())),
            }
        }
        "send" => {
            if let Some(channel) = msg.channel.as_deref() {
                let payload = if msg.args.is_empty() { msg.payload } else { Value::Array(msg.args) };
                if let Err(err) = router.dispatch_send(&sender, channel, &payload) {
                    tracing::warn!(channel, %err, "one-way IPC send rejected");
                }
            }
            None
        }
        "raw" => {
            let id = msg.id;
            let cmd = msg.cmd.as_deref().unwrap_or("");
            let res = handle_raw_window_command(cmd, &msg.payload, hwnd, on_close_to_tray);
            id.map(|req_id| match res {
                Ok(val) => encode_reply_ok(req_id, val),
                Err(err) => encode_reply_err(req_id, &err),
            })
        }
        other => {
            tracing::debug!(kind = other, "ignoring unknown WebMessage kind");
            None
        }
    }
}

fn handle_raw_window_command(
    cmd: &str,
    payload: &Value,
    hwnd: usize,
    on_close_to_tray: &dyn Fn(),
) -> Result<Value, String> {
    match cmd {
        INTERNAL_WINDOW_DRAG_CMD => {
            win32_dialogs::window_start_drag(hwnd);
            Ok(Value::Bool(true))
        }
        INTERNAL_WINDOW_TOGGLE_MAX_CMD => {
            let maximized = win32_dialogs::window_toggle_maximize(hwnd);
            Ok(json!({ "maximized": maximized }))
        }
        INTERNAL_WINDOW_MINIMIZE_CMD => {
            win32_dialogs::window_minimize(hwnd);
            Ok(Value::Bool(true))
        }
        INTERNAL_WINDOW_CLOSE_CMD => {
            on_close_to_tray();
            Ok(Value::Bool(true))
        }
        INTERNAL_WINDOW_SET_FULLSCREEN_CMD => {
            let fs = payload.as_bool().or_else(|| payload.get("fullscreen").and_then(Value::as_bool)).unwrap_or(false);
            win32_dialogs::window_set_fullscreen(hwnd, fs);
            Ok(Value::Bool(fs))
        }
        INTERNAL_WINDOW_GET_STATE_CMD => {
            #[cfg(windows)]
            let zoom = win32_dialogs::menu::zoom(hwnd, 0.0);
            #[cfg(not(windows))]
            let zoom = 1.0;
            Ok(json!({
                "maximized": win32_dialogs::window_is_maximized(hwnd),
                "fullscreen": win32_dialogs::window_is_fullscreen(hwnd),
                "zoom": zoom,
            }))
        }
        INTERNAL_WINDOW_ROUTE_HASH_CMD => Ok(Value::Bool(true)),
        INTERNAL_WINDOW_SET_ZOOM_CMD => {
            let zoom = payload.as_f64().or_else(|| payload.get("zoom").and_then(Value::as_f64)).unwrap_or(1.0);
            let zoom = zoom.clamp(0.5, 3.0);
            #[cfg(windows)]
            let zoom = win32_dialogs::menu::zoom(hwnd, zoom);
            if zoom <= 0. { return Err("WebView2 zoom failed".into()); }
            Ok(json!({ "zoom": zoom }))
        }
        other => Err(format!("unsupported raw desktop host command `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use coop_contracts::generated::ipc_channels::{
        GET_CONNECTION_CATALOG_CHANNEL, GET_LOCAL_ENVIRONMENT_BEARER_TOKEN_CHANNEL,
        GET_SNAP_SHOT_STATE_CHANNEL, GET_WSL_STATE_CHANNEL,
    };

    use super::*;
    use crate::host_port::LiveDesktopHostPort;

    #[cfg(windows)]
    #[test]
    fn drop_paths_require_trusted_origin_and_absolute_paths() -> Result<(), Box<dyn std::error::Error>> {
        let router = DesktopIpcRouter::new(Arc::new(LiveDesktopHostPort::default()));
        let trusted = "http://coop-code.localhost";
        let dispatch = |origin, paths: Value| -> Result<Value, Box<dyn std::error::Error>> {
            let raw = json!({"kind":"resolve-drop-paths","id":91,"payload":paths});
            let reply = dispatch_web_message(&router, origin, &raw.to_string(), 0, &|| {})
                .ok_or("no drop response")?;
            Ok(serde_json::from_str(&reply)?)
        };
        let paths = json!([r"F:\sample folder", "", r"\\server\share\image.png"]);
        assert_eq!(dispatch(trusted, paths.clone())?["result"], paths);
        assert_eq!(dispatch("https://invalid.example", paths)?["ok"], false);
        assert_eq!(dispatch(trusted, json!(["../bad"]))?["ok"], false);
        assert_eq!(dispatch(trusted, json!(vec!["";257]))?["ok"], false);
        Ok(())
    }

    #[test]
    fn web_message_roundtrip_routes_ipc_and_raw_window_cmds() -> Result<(), Box<dyn std::error::Error>> {
        let port = Arc::new(LiveDesktopHostPort::default());
        let router = DesktopIpcRouter::new(port);
        router.set_runtime_origin(Some(String::from("http://127.0.0.1:54321")));
        let closed = AtomicBool::new(false);

        let mobile = r#"{"kind":"invoke","channel":"desktop:manage-mobile-access","id":77,"payload":{"action":"status"}}"#;
        let queued = AtomicBool::new(false);
        let enqueue = |id: u64, payload: Value| {
            assert_eq!(id, 77);
            assert_eq!(payload["action"], "status");
            queued.store(true, Ordering::Release);
            Ok(())
        };
        let denied = dispatch_with_mobile(&router, "https://untrusted.invalid", mobile, 0, &|| {}, enqueue);
        assert!(!queued.load(Ordering::Acquire));
        assert!(denied.is_some_and(|reply| reply.contains(r#""ok":false"#)));
        assert!(dispatch_with_mobile(&router, "http://127.0.0.1:54321", mobile, 0, &|| {}, enqueue).is_none());
        assert!(queued.load(Ordering::Acquire));

        let remote = r#"{"kind":"invoke","channel":"desktop:ensure-ssh-environment","id":81,"payload":{"target":{"hostname":"fixture"}}}"#;
        let submitted = AtomicBool::new(false);
        let worker = |_lane,id,channel:&str,payload:Value|{
            assert_eq!(id,81);
            assert_eq!(channel,"desktop:ensure-ssh-environment");
            assert_eq!(payload["target"]["hostname"],"fixture");
            submitted.store(true,Ordering::Release);
            Ok(())
        };
        let route = |origin,raw| dispatch_with_workers(&router,origin,raw,0,&||{},enqueue,Some(&worker));
        assert!(route("https://untrusted.invalid",remote).is_some());
        assert!(!submitted.load(Ordering::Acquire));
        assert!(route("http://127.0.0.1:54321",remote).is_none());
        assert!(submitted.load(Ordering::Acquire));
        let dl_queued = AtomicBool::new(false);
        let ext_worker = |lane, _id, channel: &str, _payload: Value| {
            assert!(matches!(lane, WorkerLane::Extension));
            assert_eq!(channel, "desktop:preview-get-config");
            dl_queued.store(true, Ordering::Release);
            Ok(())
        };
        let dl = r#"{"kind":"invoke","channel":"desktop:preview-get-config","id":83,"payload":{"action":"downloadSidecar"}}"#;
        assert!(dispatch_with_workers(&router, "http://127.0.0.1:54321", dl, 0, &|| {}, enqueue, Some(&ext_worker)).is_none());
        assert!(dl_queued.load(Ordering::Acquire));
        let state_reply = dispatch_web_message(
            &router,
            "http://127.0.0.1:54321",
            &json!({"kind": "raw", "id": 84, "cmd": INTERNAL_WINDOW_GET_STATE_CMD, "payload": {}}).to_string(),
            0,
            &|| {},
        ).ok_or("missing state reply")?;
        let parsed_state: Value = serde_json::from_str(&state_reply)?;
        assert_eq!(parsed_state["ok"], true);
        assert_eq!(parsed_state["result"]["zoom"], 1.0);
        let cancel = r#"{"kind":"invoke","channel":"desktop:resolve-ssh-password-prompt","id":82,"payload":{"requestId":"gone","password":null}}"#;
        assert!(route("http://127.0.0.1:54321",cancel).is_some_and(|reply|reply.contains("Expired SSH prompt")));

        let catalog_reply = dispatch_web_message(
            &router,
            "http://127.0.0.1:54321",
            &json!({"kind": "invoke", "id": 1, "channel": GET_CONNECTION_CATALOG_CHANNEL, "payload": null}).to_string(),
            0,
            &|| closed.store(true, Ordering::Release),
        )
        .ok_or("missing catalog reply")?;
        let parsed_catalog: Value = serde_json::from_str(&catalog_reply)?;
        assert_eq!(parsed_catalog["ok"], true);
        assert!(parsed_catalog["result"].is_null());

        let token_reply = dispatch_web_message(
            &router,
            "http://127.0.0.1:54321",
            &json!({"kind": "invoke", "id": 2, "channel": GET_LOCAL_ENVIRONMENT_BEARER_TOKEN_CHANNEL, "payload": null}).to_string(),
            0,
            &|| {},
        )
        .ok_or("missing token reply")?;
        let parsed_token: Value = serde_json::from_str(&token_reply)?;
        assert_eq!(parsed_token["ok"], true);
        assert!(parsed_token["result"].is_string());

        let wsl_reply = dispatch_web_message(
            &router,
            "http://coop-code.localhost",
            &json!({"kind": "invoke", "id": 3, "channel": GET_WSL_STATE_CHANNEL, "payload": null}).to_string(),
            0,
            &|| {},
        )
        .ok_or("missing wsl reply")?;
        let parsed_wsl: Value = serde_json::from_str(&wsl_reply)?;
        assert_eq!(parsed_wsl["ok"], true);
        assert!(parsed_wsl["result"]["distros"].is_array());
        assert!(parsed_wsl["result"]["available"].is_boolean());

        let snap_reply = dispatch_web_message(
            &router,
            "http://coop-code.localhost",
            &json!({"kind": "invoke", "id": 4, "channel": GET_SNAP_SHOT_STATE_CHANNEL, "payload": null}).to_string(),
            0,
            &|| {},
        )
        .ok_or("missing snap reply")?;
        let parsed_snap: Value = serde_json::from_str(&snap_reply)?;
        assert_eq!(parsed_snap["ok"], true);
        assert!(parsed_snap["result"]["mode"].is_string());
        assert!(parsed_snap["result"]["shortcutRegistered"].is_boolean());

        let close_reply = dispatch_web_message(
            &router,
            "http://127.0.0.1:54321",
            &json!({"kind": "raw", "id": 5, "cmd": INTERNAL_WINDOW_CLOSE_CMD, "payload": {}}).to_string(),
            0,
            &|| closed.store(true, Ordering::Release),
        )
        .ok_or("missing close reply")?;
        assert!(closed.load(Ordering::Acquire));
        assert_eq!(serde_json::from_str::<Value>(&close_reply)?["ok"], true);
        Ok(())
    }
}
