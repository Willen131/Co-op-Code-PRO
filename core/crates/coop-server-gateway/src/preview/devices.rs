//! The local device hub is configured by the environment, never by a tool parameter.
use super::*;
use crate::ws_rpc_settings::SettingsStore;
use crate::{
    GatewayError,
    mcp_tools::{ResultValue, denied, invalid},
    ws_rpc::WsRpcOutcome,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use coop_mcp::McpError;
use std::{path::PathBuf, time::Duration};

pub(crate) fn register(install: &impl Fn(&str, Value, &[&str])) {
    let host = json!({"enum":["local","This machine"]});
    let id = json!({"type":"string","minLength":1,"maxLength":256});
    install("device_list", json!({"hostId":host}), &[]);
    install(
        "device_open",
        json!({"hostId":host,"deviceId":id,"platform":{"enum":["ios","android"]}}),
        &[],
    );
    install(
        "device_screenshot",
        json!({"hostId":host,"deviceId":id}),
        &[],
    );
    install(
        "device_close",
        json!({"hostId":host,"deviceId":id,"shutdown":{"type":"boolean"}}),
        &[],
    );
}

fn failure() -> McpError {
    invalid("Local device hub request failed")
}

async fn request(
    client: &reqwest::Client,
    origin: &str,
    path: &str,
    input: Option<Value>,
) -> ResultValue {
    let url = format!("{origin}{path}");
    let req = if let Some(input) = input {
        client.post(url).json(&input)
    } else {
        client.get(url)
    };
    let data = req
        .header("Origin", origin)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| failure())?
        .json::<Value>()
        .await
        .map_err(|_| failure())?;
    if path != "/api/devices" && data["ok"] != true {
        return Err(failure());
    }
    Ok(data)
}

fn parse_devices(data: &Value) -> Result<Vec<Value>, McpError> {
    let mut out = Vec::new();
    for (key, platform) in [("simulators", "ios"), ("emulators", "android")] {
        for d in data[key].as_array().ok_or_else(failure)? {
            let id = d["id"].as_str().ok_or_else(failure)?;
            if id.is_empty()
                || id.len() > 256
                || id.starts_with('-')
                || id.chars().any(char::is_control)
                || d["platform"] != platform
                || !d["booted"].is_boolean()
                || !d["physical"].is_boolean()
                || !d["name"].is_string()
                || !d["version"].is_string()
            {
                return Err(failure());
            }
            out.push(json!({"hostId":"local","platform":platform,"id":id,"name":d["name"],"version":d["version"],"booted":d["booted"],"physical":d["physical"]}));
        }
    }
    Ok(out)
}

fn agent() -> Option<PathBuf> {
    let root = std::env::current_exe().ok()?;
    let binary = root
        .parent()?
        .join("device-runtime")
        .join(if cfg!(windows) {
            "agent-device.exe"
        } else {
            "agent-device"
        });
    binary.is_file().then_some(binary)
}

fn select(devices: Vec<Value>, input: &Value) -> ResultValue {
    let mut choices = devices
        .into_iter()
        .filter(|d| {
            input.get("deviceId").is_none_or(|id| id == &d["id"])
                && input.get("platform").is_none_or(|p| p == &d["platform"])
        })
        .collect::<Vec<_>>();
    let Some(first) = choices.first() else {
        return Err(invalid("No matching device"));
    };
    if choices.iter().any(|d| d["platform"] != first["platform"]) {
        return Err(invalid("Specify the device platform"));
    }
    let index = choices
        .iter()
        .position(|d| d["booted"] == true)
        .unwrap_or(0);
    Ok(choices.remove(index))
}

fn png(bytes: &[u8]) -> ResultValue {
    if bytes.len() < 33 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR") {
        return Err(failure());
    }
    let dimension = |offset: usize| {
        u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    };
    let (width, height) = (dimension(16), dimension(20));
    if width == 0 || height == 0 {
        return Err(failure());
    }
    Ok(json!({"mimeType":"image/png","data":STANDARD.encode(bytes),"width":width,"height":height}))
}

pub(crate) async fn invoke(
    hub: &crate::DeviceHubProxy,
    settings: &SettingsStore,
    thread: &str,
    name: &str,
    args: &Value,
) -> ResultValue {
    let config = settings.snapshot();
    let agent_call = name.starts_with("device_");
    let name = match name {
        "device.open" => "device_open",
        "device.close" => "device_close",
        "device.list" => "device_list",
        n => n,
    };
    if config["enableDeviceSupport"] != true
        || (agent_call && config["enableAgentDeviceAccess"] != true)
    {
        return Err(denied());
    }
    let origin = hub
        .upstream_origin
        .as_deref()
        .ok_or_else(|| invalid("Local device hub is not configured"))?
        .trim_end_matches('/');
    let url = reqwest::Url::parse(origin).map_err(|_| failure())?;
    if url.scheme() != "http"
        || url.host_str() != Some("127.0.0.1")
        || url.port().is_none()
        || url.path() != "/"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(denied());
    }
    let _permit = hub.try_acquire().map_err(|_| failure())?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| failure())?;
    let sessions = &settings.device_sessions;
    let open = sessions.lock().get(thread).cloned().unwrap_or_default();
    if matches!(name, "device_close" | "device_screenshot") {
        let mut targets = open
            .into_iter()
            .filter(|d| args.get("deviceId").is_none_or(|id| id == &d["id"]))
            .collect::<Vec<_>>();
        if name == "device_screenshot" {
            let device = targets
                .pop()
                .ok_or_else(|| invalid("No matching device open in this thread"))?;
            let vendor = if device["platform"] == "ios" {
                "serve-sim"
            } else {
                "serve-emu"
            };
            let mut response = client
                .get(format!("{origin}/vendor/{vendor}/api/screenshot"))
                .header("Origin", origin)
                .query(&[("device", device["id"].as_str().ok_or_else(failure)?)])
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .map_err(|_| failure())?;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| failure())? {
                if bytes.len() + chunk.len() > 32 * 1024 * 1024 {
                    return Err(failure());
                }
                bytes.extend_from_slice(&chunk);
            }
            return Ok(json!({"device":device,"screenshot":png(&bytes)?}));
        }
        if targets.is_empty() && args.get("deviceId").is_some() {
            return Err(invalid("Device not open in this thread"));
        }
        for d in targets {
            if args["shutdown"] == true {
                if d["physical"] == true
                    || sessions
                        .lock()
                        .iter()
                        .any(|(id, other)| id != thread && other.iter().any(|o| o["id"] == d["id"]))
                {
                    return Err(denied());
                }
                let (path, body) = if d["platform"] == "ios" {
                    (
                        "/vendor/serve-sim/grid/api/shutdown",
                        json!({"udid":d["id"]}),
                    )
                } else {
                    (
                        "/api/devices/shutdown",
                        json!({"platform":"android","id":d["id"]}),
                    )
                };
                request(&client, origin, path, Some(body)).await?;
            }
            if let Some(list) = sessions.lock().get_mut(thread) {
                list.retain(|o| o["id"] != d["id"]);
            }
        }
        settings.device_revision.send_modify(|n| *n += 1);
        return Ok(json!({}));
    }
    let devices = parse_devices(&request(&client, origin, "/api/devices", None).await?)?;
    if name == "device_list" {
        let platforms = ["android", "ios"]
            .into_iter()
            .filter(|p| devices.iter().any(|d| d["platform"] == *p))
            .map(|p| json!({"platform":p,"available":true}))
            .collect::<Vec<_>>();
        let open = open
            .iter()
            .map(|d| json!({"hostId":"local","deviceId":d["id"]}))
            .collect::<Vec<_>>();
        return Ok(
            json!({"devices":devices,"open":open,"hostStatuses":{"local":{"status":"ready"}},"hosts":[{"kind":"local","id":"local","label":"This machine","platforms":platforms,"hubInstalled":true,"agentDeviceInstalled":agent().is_some()}]}),
        );
    }
    if name != "device_open" {
        return Err(denied());
    }
    let cmd = agent();
    if agent_call && cmd.is_none() {
        return Err(invalid("The agent-device runtime is not installed"));
    }
    let mut device = select(devices, args)?;
    if device["booted"] != true {
        if args["boot"] == false {
            return Err(invalid("Device is not running"));
        }
        let boot = request(
            &client,
            origin,
            "/api/devices/boot",
            Some(json!({"platform":device["platform"],"id":device["id"],"name":device["name"]})),
        )
        .await?;
        if let Some(id) = boot["serial"].as_str().or_else(|| boot["id"].as_str()) {
            device["id"] = json!(id);
        }
        device = select(
            parse_devices(&request(&client, origin, "/api/devices", None).await?)?,
            &json!({"deviceId":device["id"],"platform":device["platform"]}),
        )?;
        if device["booted"] != true {
            return Err(failure());
        }
    }
    let flag = if device["platform"] == "ios" {
        request(
            &client,
            origin,
            "/vendor/serve-sim/grid/api/start",
            Some(json!({"udid":device["id"]})),
        )
        .await?;
        "--udid"
    } else {
        "--serial"
    };
    let session = crate::auth::random_hex(16);
    let mut all = sessions.lock();
    let list = all.entry(thread.to_string()).or_default();
    list.retain(|d| d["id"] != device["id"]);
    let mut stored = device.clone();
    stored["openedAt"] = json!(crate::auth_schema::format_unix_secs_rfc3339(unix_now_secs()));
    list.push(stored.clone());
    drop(all);
    settings.device_revision.send_modify(|n| *n += 1);
    if !agent_call {
        return Ok(session_info(thread, &stored));
    }
    Ok(
        json!({"device":device,"agentDevice":{"command":cmd,"targetArgs":["--platform",device["platform"],flag,device["id"],"--session",session],"session":session},"quickStart":"Run the command with snapshot followed by targetArgs to inspect this device."}),
    )
}

fn session_info(thread: &str, device: &Value) -> Value {
    json!({"threadId":thread,"hostId":"local","deviceId":device["id"],"platform":device["platform"],"openedAt":device["openedAt"]})
}

async fn state(settings: &SettingsStore) -> Value {
    let config = settings.snapshot();
    let ready = settings.hub.get().filter(|h| h.upstream_origin.is_some());
    let mut state = json!({"hostStatus":"disabled","hostStatuses":{},"hosts":[],"sessions":[],"devices":[],
        "onboardingCompleted":config["deviceOnboardingCompleted"]==true,
        "agentAccessEnabled":config["enableAgentDeviceAccess"]==true,
        "hubBasePath":"/api/device-hub","revision":*settings.device_revision.borrow()});
    if config["enableDeviceSupport"] == true {
        if let Some(hub) = ready
            && let Ok(list) = invoke(hub, settings, "", "device.list", &json!({})).await
        {
            state["hostStatus"] = json!("ready");
            for key in ["devices", "hostStatuses", "hosts"] {
                state[key] = list[key].clone();
            }
        } else {
            state["hostStatus"] = json!("failed");
            state["hostStatuses"] =
                json!({"local":{"status":"failed","detail":"Local device hub is unavailable"}});
        }
        let sessions = settings.device_sessions.lock();
        state["sessions"] = Value::Array(
            sessions
                .iter()
                .flat_map(|(id, items)| items.iter().map(move |d| session_info(id, d)))
                .collect(),
        );
    }
    state
}

pub(super) async fn dispatch(
    settings: &Arc<SettingsStore>,
    method: &str,
    p: &Value,
    thread: &str,
) -> Result<WsRpcOutcome, GatewayError> {
    let bad = |text: &str| GatewayError::BadRequest {
        reason: text.into(),
    };
    if p.get("hostId").is_some_and(|v| v != "local") {
        return Err(bad("Only local device hosts are available"));
    }
    match method {
        "device.list" => {
            if p.get("retryHostId").is_some_and(|v| v != "local") || p.get("updateTool").is_some() {
                return Err(bad("Unsupported device management request"));
            }
            Ok(WsRpcOutcome::Unary(state(settings).await))
        }
        "device.configure" => {
            let mut patch = json!({});
            for (key, target) in [
                ("enabled", "enableDeviceSupport"),
                ("agentAccessEnabled", "enableAgentDeviceAccess"),
                ("onboardingCompleted", "deviceOnboardingCompleted"),
            ] {
                if let Some(v) = p.get(key) {
                    patch[target] = json!(
                        v.as_bool()
                            .ok_or_else(|| bad("Expected a boolean setting"))?
                    );
                }
            }
            if patch == json!({}) {
                return Err(bad("No device configuration"));
            }
            let store = settings.clone();
            tokio::task::spawn_blocking(move || store.apply_patch(&patch))
                .await
                .map_err(|_| bad("Settings unavailable"))??;
            Ok(WsRpcOutcome::Unary(state(settings).await))
        }
        "subscribeDeviceState" => {
            let store = settings.clone();
            let mut updates = store.device_revision.subscribe();
            let initial = state(settings).await;
            let (tx, rx) = tokio::sync::mpsc::channel(8);
            tokio::spawn(async move {
                loop {
                    tokio::select! {_=tx.closed()=>break, change=updates.changed()=>if change.is_err(){break}}
                    if tx.send(state(&store).await).await.is_err() {
                        break;
                    }
                }
            });
            Ok(WsRpcOutcome::LiveStream {
                initial_chunks: vec![initial],
                rx,
                is_terminal: false,
            })
        }
        "device.open" | "device.close" => {
            if p.get("deviceId")
                .is_some_and(|v| v.as_str().is_none_or(str::is_empty))
                || (method == "device.open"
                    && (!p["deviceId"].is_string()
                        || !matches!(p["platform"].as_str(), Some("android" | "ios"))))
            {
                return Err(bad("Invalid device"));
            }
            let hub = settings
                .hub
                .get()
                .ok_or_else(|| bad("Device hub unavailable"))?;
            let result = invoke(hub, settings, thread, method, p)
                .await
                .map_err(|e| bad(&e.to_string()))?;
            Ok(if method == "device.open" {
                WsRpcOutcome::Unary(result)
            } else {
                WsRpcOutcome::UnaryVoid
            })
        }
        _ => Err(bad("Unsupported device operation")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hub_discovery_requires_a_platform_and_prefers_running_emulators() -> Result<(), McpError> {
        let android = json!({"id":"pixel","name":"Pixel","platform":"android","version":"14","physical":false,"booted":false});
        let mut booted = android.clone();
        booted["booted"] = json!(true);
        booted["id"] = json!("emulator-5554");
        let mut ios = android.clone();
        ios["platform"] = json!("ios");
        let devices = parse_devices(&json!({"simulators":[ios],"emulators":[android,booted]}))?;
        assert!(select(devices.clone(), &json!({})).is_err());
        assert_eq!(
            select(devices, &json!({"platform":"android"}))?["id"],
            "emulator-5554"
        );
        assert!(parse_devices(&json!({"simulators":[],"emulators":[{}]})).is_err());
        assert!(png(b"not png").is_err());
        Ok(())
    }
}
