//! Device operations only accept configured hosts or devices attached to this environment.
use super::*;
use crate::{GatewayError, ws_rpc_settings::SettingsStore};
use std::{path::PathBuf, process::Stdio};
use tokio::process::Command;

type ResultData<T = Value> = Result<T, GatewayError>;
fn bad(reason: &str) -> GatewayError {
    GatewayError::BadRequest {
        reason: reason.into(),
    }
}
fn unavailable(reason: &str) -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: reason.into(),
    }
}

fn gateway(raw: &str) -> ResultData<reqwest::Url> {
    let url = reqwest::Url::parse(raw).map_err(|_| bad("Invalid gateway URL"))?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    if !(url.scheme() == "https" || local && url.scheme() == "http")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(bad("Expected an HTTPS gateway URL"));
    }
    Ok(url)
}

pub(super) async fn identity(settings: &Arc<SettingsStore>, p: &Value) -> ResultData {
    let base = std::env::var("AGENT_DEVICE_DAEMON_BASE_URL")
        .ok()
        .and_then(|s| {
            s.trim()
                .trim_end_matches('/')
                .strip_suffix("/v1/agent-device")
                .map(str::to_string)
        });
    let raw = p["gatewayUrl"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or(base.as_deref())
        .ok_or_else(|| bad("No gateway URL"))?;
    let target = gateway(raw)?;
    let url = target.as_str().trim_end_matches('/');
    let (token, source) = if let Some(value) = p["agentToken"]
        .as_str()
        .filter(|s| !s.is_empty() && *s != crate::settings_secrets::SECRET_REDACTED)
    {
        (value.to_owned(), "entered")
    } else {
        if p["agentToken"].is_object() {
            return Err(bad("Secret reference is unavailable"));
        }
        let saved = if let Some(id) = p["hostId"].as_str() {
            let store = settings.clone();
            let id = id.to_owned();
            let target = target.clone();
            tokio::task::spawn_blocking(move || store.simlock_credential(&id, &target))
                .await
                .map_err(|_| unavailable("Cannot resolve credential"))??
        } else {
            None
        };
        if let Some(token) = saved {
            (token, "settings")
        } else if base
            .as_deref()
            .and_then(|b| gateway(b).ok())
            .is_some_and(|b| b.origin() == target.origin())
        {
            (
                std::env::var("AGENT_DEVICE_DAEMON_AUTH_TOKEN")
                    .map_err(|_| bad("No gateway credential"))?,
                "env",
            )
        } else {
            return Err(bad("No credential for this gateway"));
        }
    };
    if token.trim().is_empty() {
        return Err(bad("Missing credential"));
    }
    let err = |_| unavailable("Could not verify Simlock identity");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(err)?;
    let response = client
        .get(format!("{url}/v1/identity"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(err)?;
    if !response.status().is_success() {
        return Err(unavailable("The gateway rejected the request"));
    }
    let user = response.json::<Value>().await.map_err(err)?;
    if user["role"] != "agent" || user["name"].as_str().is_none_or(str::is_empty) {
        return Err(bad("Expected an agent identity"));
    }
    Ok(json!({"signedInAs":user["name"],"gatewayUrl":url,"tokenSource":source}))
}

async fn run(mut cmd: Command) -> ResultData<String> {
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| unavailable("Device operation timed out"))?
        .map_err(|_| unavailable("Device tool unavailable"))?;
    if !out.status.success() {
        return Err(unavailable("Device command failed"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

pub(super) async fn ssh(p: &Value) -> ResultData {
    let target = p["target"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && !s.starts_with('-')
                && s.len() <= 255
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-._@:[]".contains(&c))
        })
        .ok_or_else(|| bad("Invalid SSH target"))?;
    let id = p["id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && *s != "local"
                && s.len() <= 128
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        })
        .ok_or_else(|| bad("Invalid SSH host id"))?;
    let label = p["label"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| bad("Invalid host label"))?;
    let binary = if cfg!(windows) {
        PathBuf::from(std::env::var_os("SystemRoot").ok_or_else(|| bad("Missing system root"))?)
            .join("System32/OpenSSH/ssh.exe")
    } else {
        PathBuf::from("/usr/bin/ssh")
    };
    let mut cmd = Command::new(binary);
    cmd.args([
        "-F",
        "none",
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "UpdateHostKeys=no",
        "-o",
        "ConnectTimeout=7",
        "-o",
        "ClearAllForwardings=yes",
    ]);
    if let Some(port) = p.get("port") {
        cmd.arg("-p").arg(
            port.as_u64()
                .filter(|p| (1..=65535).contains(p))
                .ok_or_else(|| bad("Invalid SSH port"))?
                .to_string(),
        );
    }
    if let Some(file) = p.get("identityFile") {
        let path = PathBuf::from(file.as_str().ok_or_else(|| bad("Invalid key path"))?);
        if !path.is_absolute() || !path.is_file() || path.to_string_lossy().starts_with(r"\\") {
            return Err(bad("Expected an absolute local key file"));
        }
        cmd.arg("-i").arg(path);
    }
    cmd.arg(target).arg("printf 'coop-probe\\n'; for tool in adb xcrun expo-device-hub agent-device; do if command -v \"$tool\" >/dev/null 2>&1; then echo \"$tool\"; fi; done");
    let out = run(cmd).await?;
    let has = |name: &str| out.lines().any(|line| line.trim() == name);
    if !has("coop-probe") {
        return Err(unavailable("No SSH host probe response"));
    }
    Ok(
        json!({"kind":"ssh","id":id,"label":label,"hubInstalled":has("expo-device-hub"),"agentDeviceInstalled":has("agent-device"),
        "platforms":[{"platform":"ios","available":has("xcrun")},{"platform":"android","available":has("adb")}]}),
    )
}

async fn shell(serial: &str, args: &[&str]) -> ResultData<String> {
    let sdk = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| {
            p.join(if cfg!(windows) {
                "platform-tools/adb.exe"
            } else {
                "platform-tools/adb"
            })
        })
        .find(|p| p.is_file())
        .ok_or_else(|| unavailable("Android SDK unavailable"))?;
    let mut cmd = Command::new(sdk);
    cmd.args(["-s", serial, "shell"]).args(args);
    run(cmd).await
}

pub(super) async fn android(settings: &SettingsStore, p: &Value, write: bool) -> ResultData {
    let serial = p["deviceId"]
        .as_str()
        .filter(|s| {
            s.strip_prefix("emulator-")
                .and_then(|n| n.parse::<u16>().ok())
                .is_some()
        })
        .ok_or_else(|| bad("Expected an Android emulator"))?;
    if p.get("hostId").is_some_and(|id| id != "local")
        || settings.snapshot()["enableDeviceSupport"] != true
        || !settings
            .device_sessions
            .lock()
            .values()
            .flatten()
            .any(|d| d["id"] == serial && d["platform"] == "android" && d["physical"] == false)
    {
        return Err(bad("Android emulator is not open"));
    }
    if write {
        match p["type"].as_str() {
            Some("setAppearance") => {
                let mode = match p["value"].as_str() {
                    Some("dark") => "yes",
                    Some("light") => "no",
                    _ => return Err(bad("Invalid appearance")),
                };
                shell(serial, &["cmd", "uimode", "night", mode]).await?;
            }
            Some("setTextSize") => {
                let size = match p["value"].as_str() {
                    Some("small") => "0.85",
                    Some("default") => "1.0",
                    Some("large") => "1.15",
                    Some("extra-large") => "1.3",
                    _ => return Err(bad("Invalid text size")),
                };
                shell(serial, &["settings", "put", "system", "font_scale", size]).await?;
            }
            Some("setToggle") if p["setting"] == "reduceMotion" => {
                let v = if p["value"].as_bool().ok_or_else(|| bad("Missing toggle"))? {
                    "0"
                } else {
                    "1"
                };
                for k in [
                    "animator_duration_scale",
                    "transition_animation_scale",
                    "window_animation_scale",
                ] {
                    shell(serial, &["settings", "put", "global", k, v]).await?;
                }
            }
            _ => return Err(bad("Unsupported Android operation")),
        }
    }
    let (night, scale, speed, wifi, app) = tokio::join!(
        shell(serial, &["cmd", "uimode", "night"]),
        shell(serial, &["settings", "get", "system", "font_scale"]),
        shell(
            serial,
            &["settings", "get", "global", "animator_duration_scale"]
        ),
        shell(serial, &["settings", "get", "global", "wifi_on"]),
        shell(serial, &["dumpsys", "window"])
    );
    let mut result = json!({});
    if let Ok(v) = night {
        if v.contains("yes") {
            result["appearance"] = json!("dark")
        } else if v.contains("no") {
            result["appearance"] = json!("light")
        }
    }
    if let Some(v) = scale
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite())
    {
        result["textSize"] = json!(if v <= 0.9 {
            "small"
        } else if v >= 1.25 {
            "extra-large"
        } else if v >= 1.1 {
            "large"
        } else {
            "default"
        });
    }
    if let Some(v) = speed.ok().and_then(|s| s.parse::<f64>().ok()) {
        result["reduceMotion"] = json!(v == 0.)
    }
    if let Ok(v) = wifi
        && matches!(v.as_str(), "1" | "0")
    {
        result["networkEnabled"] = json!(v == "1")
    }
    let focused = app.ok().and_then(|s| {
        regex::Regex::new(r"m(?:CurrentFocus|FocusedApp)=\w+\{[^ ]+ u\d+ ([^/ ]+)/")
            .ok()?
            .captures(&s)
            .map(|c| json!({"id":&c[1]}))
    });
    if result == json!({}) && focused.is_none() {
        return Err(unavailable("No device detail available"));
    }
    Ok(
        json!({"hostId":"local","deviceId":serial,"settings":result,"foregroundApp":focused,"readAt":crate::auth_schema::format_unix_secs_rfc3339(unix_now_secs())}),
    )
}
