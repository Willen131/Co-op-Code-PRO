//! Local desktop previews use a private Chromium profile per tab, never a WebView2 user profile.
use crate::ipc_router::IpcError;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use coop_contracts::generated::ipc_channels::*;
use coop_preview_engine::picker;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

mod artifacts;
#[cfg(windows)]
pub(crate) use artifacts::screenshot;
#[cfg(windows)]
pub(crate) use page::FIND;
mod page;
mod process;
mod recording;
mod settings;
#[cfg(test)]
mod tests;
#[cfg(windows)]
pub(crate) mod visible;

use process::Tab;
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;
type Reply = Result<Value, IpcError>;
type PickerOutput = Arc<dyn Fn(Value) + Send + Sync>;

fn pick_result(raw: &Value) -> Result<Value, &'static str> {
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let now = artifacts::timestamp().map_err(|_| "Picker timestamp unavailable")?;
    picker::submission(raw, &format!("{:032x}", rand::random::<u128>()), &now)
}

#[derive(Default)]
pub(crate) struct PreviewIpcHost {
    picker_output: std::sync::OnceLock<PickerOutput>,
    tabs: Mutex<HashMap<String, Arc<Tab>>>,
    lifecycle: Mutex<()>,
    settings: Mutex<settings::Settings>,
}

pub(crate) fn supports(channel: &str) -> bool {
    matches!(
        channel,
        PREVIEW_CREATE_TAB_CHANNEL
            | PREVIEW_SET_FORWARDED_SHORTCUTS_CHANNEL
            | PREVIEW_SET_ANNOTATION_THEME_CHANNEL
            | PREVIEW_SET_ANNOTATION_SEND_ENABLED_CHANNEL
            | PREVIEW_CLOSE_TAB_CHANNEL
            | PREVIEW_NAVIGATE_CHANNEL
            | PREVIEW_GO_BACK_CHANNEL
            | PREVIEW_GO_FORWARD_CHANNEL
            | PREVIEW_REFRESH_CHANNEL
            | PREVIEW_HARD_RELOAD_CHANNEL
            | PREVIEW_STOP_LOADING_CHANNEL
            | PREVIEW_PICK_ELEMENT_CHANNEL
            | PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL
            | PREVIEW_FIND_IN_PAGE_CHANNEL
            | PREVIEW_STOP_FIND_IN_PAGE_CHANNEL
            | PREVIEW_ZOOM_IN_CHANNEL
            | PREVIEW_ZOOM_OUT_CHANNEL
            | PREVIEW_RESET_ZOOM_CHANNEL
            | PREVIEW_SET_ZOOM_FACTOR_CHANNEL
            | PREVIEW_SET_COLOR_SCHEME_CHANNEL
            | PREVIEW_SET_AUDIO_MUTED_CHANNEL
            | PREVIEW_CAPTURE_SCREENSHOT_CHANNEL
            | PREVIEW_RECORDING_START_CHANNEL
            | PREVIEW_RECORDING_STOP_CHANNEL
            | PREVIEW_RECORDING_SAVE_CHANNEL
    )
}

fn error(channel: &str, message: &str) -> IpcError {
    IpcError::Host {
        channel: channel.into(),
        message: message.into(),
    }
}

fn invalid(channel: &str) -> IpcError {
    IpcError::InvalidPayload {
        channel: channel.into(),
        reason: "Invalid preview parameters".into(),
    }
}

fn surface_request(channel: &str, p: &Value) -> Reply {
    let request = &p["surfaceRequest"];
    if !request["id"].is_u64() || !request["token"].as_str().is_some_and(|s| s.len() == 36) {
        return Err(invalid(channel));
    }
    Ok(json!({"id":request["id"],"token":request["token"]}))
}

pub(crate) fn options(channel: &str, p: &Value, home: &Path) -> Reply {
    let bad = || invalid(channel);
    let mut options = json!({});
    if channel == PREVIEW_CREATE_TAB_CHANNEL
        && p.get("serverTab").is_some()
        && p["nativeSlot"] != true
    {
        return Err(error(
            channel,
            "A server tab must use its own browser stream",
        ));
    }
    if channel == PREVIEW_SET_ZOOM_FACTOR_CHANNEL
        || channel == PREVIEW_CREATE_TAB_CHANNEL && p.get("zoomFactor").is_some()
    {
        let zoom = p["zoomFactor"]
            .as_f64()
            .filter(|n| (0.25..=5.).contains(n))
            .ok_or_else(bad)?;
        options["zoomFactor"] = json!(zoom);
    }
    if channel == PREVIEW_SET_COLOR_SCHEME_CHANNEL
        || channel == PREVIEW_CREATE_TAB_CHANNEL && p.get("colorScheme").is_some()
    {
        if !matches!(p["colorScheme"].as_str(), Some("system" | "dark" | "light")) {
            return Err(bad());
        }
        options["colorScheme"] = p["colorScheme"].clone();
    }
    match channel {
        // This picker only attaches. A send capability hint must never grant
        // the page permission to submit a message.
        PREVIEW_SET_ANNOTATION_SEND_ENABLED_CHANNEL => {
            if !p["enabled"].is_boolean() {
                return Err(bad());
            }
        }
        PREVIEW_RECORDING_START_CHANNEL => {
            let fps = match p.get("fps") {
                None => {
                    let settings = crate::host_port::read_client_settings_file(
                        &home.join("userdata/client-settings.json"),
                    );
                    if settings["browserRecordingFrameRate"] == 60 {
                        60
                    } else {
                        30
                    }
                }
                Some(value) => value
                    .as_u64()
                    .filter(|f| matches!(f, 30 | 60))
                    .ok_or_else(bad)?,
            };
            let bitrate = coop_ffi_desktop_os::calculate_bitrate(WIDTH, HEIGHT, fps as u32);
            options = json!({"fps":fps,"bitrateBps":bitrate});
        }
        PREVIEW_NAVIGATE_CHANNEL => {
            let raw = p["url"]
                .as_str()
                .filter(|s| s.len() <= 2048)
                .ok_or_else(bad)?;
            let url = reqwest::Url::parse(raw).map_err(|_| bad())?;
            if !matches!(url.scheme(), "http" | "https")
                || url.password().is_some()
                || !url.username().is_empty()
            {
                return Err(bad());
            }
            options["url"] = json!(url.as_str());
        }
        PREVIEW_SET_AUDIO_MUTED_CHANNEL => {
            options["audioMuted"] = json!(p["audioMuted"].as_bool().ok_or_else(bad)?)
        }
        PREVIEW_FIND_IN_PAGE_CHANNEL => {
            let text = p["text"]
                .as_str()
                .filter(|s| !s.is_empty() && s.encode_utf16().count() <= 1000)
                .ok_or_else(bad)?;
            options = json!({"text":text,"forward":p["forward"].as_bool().ok_or_else(bad)?,"newSession":p["newSession"].as_bool().ok_or_else(bad)?});
        }
        _ => {}
    }
    Ok(options)
}

pub(crate) fn tab_id<'a>(channel: &str, p: &'a Value) -> Result<&'a str, IpcError> {
    p["tabId"]
        .as_str()
        .filter(|s| {
            !s.is_empty() && s.trim() == *s && s.len() <= 1024 && !s.chars().any(char::is_control)
        })
        .ok_or_else(|| invalid(channel))
}

impl PreviewIpcHost {
    #[cfg(any(windows, test))]
    pub(crate) fn set_picker_output(
        &self,
        tx: tokio::sync::mpsc::Sender<crate::host_port::HostOutboundEvent>,
        wake: impl Fn() + Send + Sync + 'static,
    ) {
        self.picker_output.get_or_init(|| {
            Arc::new(move |payload| {
                if tx
                    .try_send(crate::host_port::HostOutboundEvent {
                        channel: "desktop:surface-result".into(),
                        payload,
                    })
                    .is_ok()
                {
                    wake();
                } else {
                    tracing::warn!("Picker output disconnected or full");
                }
            })
        });
    }

    pub(crate) fn invoke(
        &self,
        channel: &str,
        p: &Value,
        home: Option<&Path>,
        emit: impl Fn(&str, &Value) -> Result<(), IpcError>,
    ) -> Reply {
        if !supports(channel) {
            return Err(IpcError::UnknownChannel {
                channel: channel.into(),
            });
        }
        if matches!(
            channel,
            PREVIEW_SET_FORWARDED_SHORTCUTS_CHANNEL | PREVIEW_SET_ANNOTATION_THEME_CHANNEL
        ) {
            return self.configure(channel, p);
        }
        let id = tab_id(channel, p)?;
        let home = home.ok_or_else(|| error(channel, "Missing desktop home"))?;
        if channel == PREVIEW_RECORDING_SAVE_CHANNEL {
            return artifacts::recording(home, id, p);
        }
        let options = options(channel, p, home)?;
        let (tab, mut response) = match channel {
            PREVIEW_CREATE_TAB_CHANNEL => {
                let _lifecycle = self.lifecycle.lock();
                {
                    let mut tabs = self.tabs.lock();
                    tabs.retain(|_, tab| tab.alive());
                    if tabs.len() >= 8 || tabs.contains_key(id) {
                        return Err(error(
                            channel,
                            "Tab already open or preview capacity reached",
                        ));
                    }
                }
                let tab = Arc::new(Tab::new(
                    home,
                    self.settings.lock().clone(),
                    self.picker_output.get().cloned(),
                )?);
                let mut state = tab.request(channel, options)?["state"].take();
                if !state.is_object() {
                    return Err(error(channel, "Invalid preview state"));
                }
                state["tabId"] = json!(id);
                self.tabs.lock().insert(id.into(), tab.clone());
                if let Err(err) = emit(PREVIEW_STATE_CHANGE_CHANNEL, &state) {
                    self.tabs.lock().remove(id);
                    let _ = tab.request(PREVIEW_CLOSE_TAB_CHANNEL, json!({}));
                    return Err(err);
                }
                return Ok(Value::Null);
            }
            PREVIEW_CLOSE_TAB_CHANNEL => {
                let _lifecycle = self.lifecycle.lock();
                let tab = self
                    .tabs
                    .lock()
                    .remove(id)
                    .ok_or_else(|| error(channel, "Unknown tab"))?;
                tab.request(channel, options)?;
                return Ok(Value::Null);
            }
            _ => {
                let tab = self
                    .tabs
                    .lock()
                    .get(id)
                    .cloned()
                    .ok_or_else(|| error(channel, "Unknown tab"))?;
                if channel == PREVIEW_SET_ANNOTATION_SEND_ENABLED_CHANNEL {
                    return Ok(Value::Null);
                }
                if channel == PREVIEW_PICK_ELEMENT_CHANNEL {
                    return tab.request(channel, surface_request(channel, p)?);
                }
                if channel == PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL {
                    return tab.request(channel, options);
                }
                let reply = tab.request(channel, options);
                if reply.is_err() && !tab.alive() {
                    let mut tabs = self.tabs.lock();
                    if tabs.get(id).is_some_and(|t| Arc::ptr_eq(t, &tab)) {
                        tabs.remove(id);
                    }
                    return reply;
                }
                if !self
                    .tabs
                    .lock()
                    .get(id)
                    .is_some_and(|t| Arc::ptr_eq(t, &tab))
                {
                    return Err(error(channel, "Tab closed"));
                }
                (tab, reply?)
            }
        };
        if let Some(reason) = response["failure"].as_str() {
            let stage = if channel == PREVIEW_CAPTURE_SCREENSHOT_CHANNEL {
                "screenshot"
            } else {
                "recording-start"
            };
            return Ok(json!({"_tag":"PreviewCaptureFailure","stage":stage,"reason":reason}));
        }
        let mut state = response["state"].take();
        if !state.is_object() {
            return Err(error(channel, "Invalid preview state"));
        }
        state["tabId"] = json!(id);
        if channel == PREVIEW_CAPTURE_SCREENSHOT_CHANNEL {
            return artifacts::screenshot(home, id, &state, &response["result"]);
        }
        if channel == PREVIEW_RECORDING_START_CHANNEL {
            if let Err(err) = emit(PREVIEW_STATE_CHANGE_CHANNEL, &state) {
                let _ = tab.request(PREVIEW_RECORDING_STOP_CHANNEL, json!({"discard":true}));
                return Err(err);
            }
            return Ok(json!({"tabId":id,"recording":true}));
        }
        if channel == PREVIEW_RECORDING_STOP_CHANNEL {
            emit(PREVIEW_STATE_CHANGE_CHANNEL, &state)?;
            if response["result"]["failed"] == true {
                return Err(error(channel, "Could not finalize preview recording"));
            }
            return artifacts::recording(home, id, &response["result"]);
        }
        if matches!(
            channel,
            PREVIEW_FIND_IN_PAGE_CHANNEL | PREVIEW_STOP_FIND_IN_PAGE_CHANNEL
        ) {
            let mut result = response["result"].take();
            result["tabId"] = json!(id);
            emit(PREVIEW_FIND_RESULT_CHANNEL, &result)?;
        } else {
            emit(PREVIEW_STATE_CHANGE_CHANNEL, &state)?;
        }
        Ok(Value::Null)
    }
}
