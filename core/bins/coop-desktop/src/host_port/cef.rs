//! Windows CEF uses one visible DComp slot and one flattened CDP session per preview tab.
use super::{DesktopHostPort, IpcError, LiveDesktopHostPort, SidecarSurfacePump};
use crate::sidecar_host::LiveCefSidecarBackend;
use coop_contracts::generated::ipc_channels::*;
use coop_preview_engine::cdp_transport::CefControl;
use coop_preview_engine::underlay_fallback::expected_scale_factor_milli;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{runtime::Handle, sync::watch};

type Reply = Result<Value, IpcError>;
const DEADLINE: Duration = Duration::from_secs(8);

fn error(channel: &str, message: &str) -> IpcError {
    IpcError::Host {
        channel: channel.into(),
        message: message.into(),
    }
}

#[derive(Clone)]
enum LayoutCommand {
    Show { session: String, config: Value, closed: Arc<std::sync::atomic::AtomicBool> },
    Hide,
}

struct Connection {
    pid: u32,
    runtime: Handle,
    control: CefControl,
    layout: watch::Sender<Option<LayoutCommand>>,
}

#[derive(Clone)]
struct Tab {
    color_scheme: &'static str,
    theme: Arc<tokio::sync::Mutex<()>>,
    desired_dark: Arc<std::sync::atomic::AtomicBool>,
    zoom: Arc<tokio::sync::Mutex<connection::Zoom>>,
    target: String,
    generation: u64,
    session: String,
    software_requested: bool,
    closed: Arc<std::sync::atomic::AtomicBool>,
    muted: bool,
}

pub(super) struct Preview {
    connection: Option<Arc<Connection>>,
    hwnd: Option<usize>,
    window_visible: bool,
    tabs: HashMap<String, Tab>,
    selected: Option<String>,
    slot: Value,
    client_version: Option<(u64, u64)>,
    revision: u64,
}

impl Default for Preview {
    fn default() -> Self {
        Self {
            connection: None,
            hwnd: None,
            window_visible: true,
            tabs: HashMap::new(),
            selected: None,
            slot: Value::Null,
            client_version: None,
            revision: 0,
        }
    }
}

impl Preview {
    fn apply(&mut self, pump: &mut SidecarSurfacePump) -> Result<(), IpcError> {
        let Some(conn) = &self.connection else {
            return Ok(());
        };
        let Some(id) = &self.selected else {
            conn.layout.send_replace(Some(LayoutCommand::Hide));
            return Ok(());
        };
        let Some(tab) = self.tabs.get(id) else {
            conn.layout.send_replace(Some(LayoutCommand::Hide));
            return Ok(());
        };
        if self.hwnd.is_none() || !self.slot["rect"].is_object() {
            conn.layout.send_replace(Some(LayoutCommand::Hide));
            return Ok(());
        }
        // The sidecar assigns target-N generation N. Revision 1 belongs to its initial 800x600 view.
        self.revision = self.revision.max(1).saturating_add(1);
        let mut patch = self.slot.clone();
        patch["tabId"] = json!(id);
        patch["generation"] = json!(tab.generation);
        patch["layoutRevision"] = json!(self.revision);
        pump.apply_slot_payload(&patch)
            .map_err(|e| error(PREVIEW_SET_SHOWN_CHANNEL, &e.to_string()))?;
        let Some(lease) = pump.current_lease() else {
            conn.layout.send_replace(Some(LayoutCommand::Hide));
            return Ok(());
        };
        let cmd = if lease.visible && self.window_visible && self.hwnd.is_some() {
            LayoutCommand::Show {
                closed: tab.closed.clone(),
                session: tab.session.clone(),
                config: json!({
                    "pixelWidth":lease.slot_rect.width, "pixelHeight":lease.slot_rect.height,
                    "scaleFactorMilli":expected_scale_factor_milli(lease.dpr),
                    "frameGeneration":lease.layout_revision
                }),
            }
        } else {
            LayoutCommand::Hide
        };
        conn.layout.send_replace(Some(cmd));
        Ok(())
    }

    fn change_slot(&mut self, pump: &mut SidecarSurfacePump, p: &Value) -> Reply {
        let channel = PREVIEW_SET_SHOWN_CHANNEL;
        let object = p
            .as_object()
            .ok_or_else(|| error(channel, "Invalid CEF slot"))?;
        let id = if object.contains_key("tabId") {
            Some(crate::preview_ipc::tab_id(channel, p)?.to_owned())
        } else {
            self.selected.clone().or_else(|| {
                (self.tabs.len() == 1)
                    .then(|| self.tabs.keys().next().cloned())
                    .flatten()
            })
        };
        let switching = self.selected != id;
        if switching && self.selected.is_some() && p["shown"] == false {
            return Ok(json!({"ok":true}));
        }
        let previous = if switching { None } else { self.client_version };
        let generation = p["generation"]
            .as_u64()
            .unwrap_or(previous.map_or(1, |v| v.0));
        let revision = p["layoutRevision"]
            .as_u64()
            .or_else(|| p["frameGeneration"].as_u64());
        if previous.is_some_and(|(g, r)| {
            generation < g || (generation == g && revision.is_some_and(|n| n < r))
        }) {
            return Ok(json!({"ok":true}));
        }
        let mut next = if self.slot.is_object() {
            self.slot.clone()
        } else {
            json!({})
        };
        for key in [
            "rect",
            "viewport",
            "clips",
            "dpr",
            "radius",
            "shown",
            "modal",
            "occlusionRects",
        ] {
            if let Some(value) = object.get(key).filter(|v| !v.is_null()) {
                next[key] = value.clone();
            }
        }
        if let Some(scale) = object.get("scaleFactor") {
            next["dpr"] = scale.clone();
        }
        if let Some(radius) = object.get("cornerRadius") {
            next["radius"] = radius.clone();
        }
        if !object.contains_key("rect") && object.contains_key("width") {
            next["rect"] = json!({"x":p["x"],"y":p["y"],"width":p["width"],"height":p["height"]});
        }
        if switching {
            pump.select_cef_tab(id.as_deref().unwrap_or("primary"));
            self.selected = id;
        }
        let old = std::mem::replace(&mut self.slot, next);
        if let Err(err) = self.apply(pump) {
            self.slot = old;
            pump.select_cef_tab(self.selected.as_deref().unwrap_or("primary"));
            self.client_version = None;
            return Err(err);
        }
        self.client_version = Some((
            generation,
            revision.unwrap_or_else(|| previous.filter(|v| v.0 == generation).map_or(0, |v| v.1)),
        ));
        Ok(json!({"ok":true}))
    }
}

impl LiveDesktopHostPort {
    pub(super) fn sync_cef_theme(&self) {
        let state = self.cef.lock();
        let Some(conn) = &state.connection else { return };
        for tab in state.tabs.values().filter(|tab| tab.color_scheme == "system") {
            tab.desired_dark.store(self.tab_dark("system"), std::sync::atomic::Ordering::Release);
            let tab = tab.clone();
            let pipe = conn.clone();
            conn.runtime.spawn(async move {
                if let Err(err) = pipe.apply_theme(SET_THEME_CHANNEL, &tab).await {
                    tracing::warn!(%err, "CEF theme update failed");
                }
            });
        }
    }

    pub fn cef_preview_active(&self) -> bool {
        self.cef.lock().connection.is_some()
    }

    pub(crate) fn set_cef_preview(
        &self,
        runtime: &Handle,
        backend: Option<&LiveCefSidecarBackend>,
    ) {
        // The resident loop synchronizes the selected engine before the first
        // request, including when no CEF sidecar is installed. Pipe-backed
        // picks must also complete asynchronously on the shared preview lane.
        self.visibility.runtime.get_or_init(|| runtime.clone());
        if let Some(tx) = self.outbound_tx.lock().as_ref() {
            self.preview
                .set_picker_output(tx.clone(), crate::native_host::signal_ui_wake);
        }
        let pid = backend.and_then(LiveCefSidecarBackend::active_pid);
        if self.cef.lock().connection.as_ref().map(|c| c.pid) == pid {
            return;
        }
        // Release `self.cef` lock BEFORE closing child WebView2 surfaces to prevent UI STA reentrancy deadlock.
        if pid.is_some() {
            self.close_surface_guests();
        }
        let connection = pid
            .zip(backend.and_then(LiveCefSidecarBackend::control))
            .map(|(pid, pipe)| Arc::new(Connection::new(pid, runtime.clone(), pipe)));
        let mut state = self.cef.lock();
        if state.connection.as_ref().map(|c| c.pid) == pid {
            return;
        }
        let hwnd = (connection.is_some() && self.current_hwnd() != 0).then(|| self.current_hwnd());
        let window_visible = state.window_visible;
        let mut pump = self.surface_pump.lock();
        pump.select_cef_tab("primary");
        pump.set_hwnd(hwnd);
        *state = Preview {
            connection,
            hwnd,
            window_visible,
            revision: state.revision,
            ..Preview::default()
        };
    }

    pub(crate) fn set_cef_window_visible(&self, visible: bool) {
        let mut state = self.cef.lock();
        if state.window_visible == visible {
            return;
        }
        state.window_visible = visible;
        if state.connection.is_none() {
            return;
        }
        if !visible {
            if let Some(conn) = &state.connection {
                conn.layout.send_replace(Some(LayoutCommand::Hide));
            }
            return;
        }
        let mut pump = self.surface_pump.lock();
        if let Err(err) = state.apply(&mut pump) {
            tracing::warn!(%err, "failed to resume CEF slot visibility");
        }
    }

    pub(super) fn bind_cef_hwnd(&self, hwnd: Option<usize>) {
        let mut state = self.cef.lock();
        if state.connection.is_none() || state.hwnd == hwnd {
            return;
        }
        let mut pump = self.surface_pump.lock();
        pump.set_hwnd(hwnd);
        state.hwnd = hwnd;
        if hwnd.is_none() {
            pump.select_cef_tab(state.selected.as_deref().unwrap_or("primary"));
            if let Some(conn) = &state.connection {
                conn.layout.send_replace(Some(LayoutCommand::Hide));
            }
            return;
        }
        if let Err(err) = state.apply(&mut pump) {
            tracing::warn!(%err, "failed to restore CEF slot");
        }
    }

    pub(super) fn cef_slot(&self, p: &Value) -> Reply {
        if p["focused"] == true || p["shown"] == true {
            crate::win32_dialogs::menu::cancel();
        }
        self.cef
            .lock()
            .change_slot(&mut self.surface_pump.lock(), p)
    }

    pub(super) fn cef_frame(&self, event: &Value) -> Result<bool, IpcError> {
        let mut state = self.cef.lock();
        if state.connection.is_some() {
            let tab = state.selected.as_ref().and_then(|id| state.tabs.get(id));
            if !state.window_visible || state.hwnd.is_none() || state.slot["shown"] == false
                || !tab.is_some_and(|tab| {
                    event["params"]["targetId"].as_str() == Some(tab.target.as_str())
                        && event["sessionId"].as_str() == Some(tab.session.as_str())
                })
            {
                return SidecarSurfacePump::discard_cef_frame(event);
            }
        }
        let mut pump = self.surface_pump.lock();
        if state.connection.is_some() && !pump.current_lease().is_some_and(|lease| lease.visible) {
            return SidecarSurfacePump::discard_cef_frame(event);
        }
        // Ingestion takes ownership even when the generation, dimensions or revision are stale.
        let imported = pump.ingest_cdp_event_direct(event).inspect_err(|err| {
            tracing::warn!(%err, "CEF frame import failed");
        })?;
        let commands = pump.drain_cdp_commands();
        if !imported || commands.is_empty() {
            return Ok(imported);
        }
        let Some(conn) = state.connection.clone() else {
            return Ok(imported);
        };
        let Some(id) = state.selected.clone() else {
            return Ok(imported);
        };
        let Some(tab) = state.tabs.get_mut(&id) else {
            return Ok(imported);
        };
        if event["params"]["kind"] != "dxgi" || tab.software_requested {
            return Ok(imported);
        }
        if let Some(crate::underlay_host::underlay_dcomp::DCompMountOutcome::FallbackTriggered {
            reason,
            ..
        }) = &pump.host().last_mount_outcome
        {
            tracing::warn!(%reason, "switching CEF target to software rendering");
        }
        tab.software_requested = true;
        let session = tab.session.clone();
        let pipe = conn.control.clone();
        conn.runtime.spawn(async move {
            for command in commands {
                if let Some(method) = command["method"].as_str()
                    && let Err(err) = pipe
                        .call(Some(&session), method, command["params"].clone(), DEADLINE)
                        .await
                {
                    tracing::warn!(%err, "CEF software fallback failed");
                }
            }
        });
        Ok(false)
    }

    pub(super) fn cef_command(&self, channel: &str, p: &Value) -> Reply {
        let id = crate::preview_ipc::tab_id(channel, p)?;
        if !crate::preview_ipc::visible::supports(channel) && !matches!(
            channel,
            PREVIEW_SET_AUDIO_MUTED_CHANNEL
                | PREVIEW_SET_ANNOTATION_SEND_ENABLED_CHANNEL
                | PREVIEW_CREATE_TAB_CHANNEL
                | PREVIEW_SET_COLOR_SCHEME_CHANNEL
                | PREVIEW_SET_ZOOM_FACTOR_CHANNEL
                | PREVIEW_ZOOM_IN_CHANNEL
                | PREVIEW_ZOOM_OUT_CHANNEL
                | PREVIEW_RESET_ZOOM_CHANNEL
                | PREVIEW_CLOSE_TAB_CHANNEL
                | PREVIEW_NAVIGATE_CHANNEL
                | PREVIEW_GO_BACK_CHANNEL
                | PREVIEW_GO_FORWARD_CHANNEL
                | PREVIEW_REFRESH_CHANNEL
                | PREVIEW_HARD_RELOAD_CHANNEL
                | PREVIEW_STOP_LOADING_CHANNEL
        ) {
            return Err(error(channel, "Unsupported CEF preview command"));
        }
        let home = self
            .home_dir()
            .ok_or_else(|| error(channel, "Missing desktop home"))?;
        let options = crate::preview_ipc::options(channel, p, home)?;
        let (conn, tab) = {
            let state = self.cef.lock();
            let conn = state
                .connection
                .clone()
                .ok_or_else(|| error(channel, "CEF disconnected"))?;
            let tab = state.tabs.get(id).cloned();
            if channel == PREVIEW_CREATE_TAB_CHANNEL && tab.is_some() {
                return Err(error(channel, "Tab already open"));
            }
            if tab.is_none() && state.tabs.len() >= 8 {
                return Err(error(channel, "Preview capacity reached"));
            }
            (conn, tab)
        };
        // Preview commands run on desktop-remote-ipc, outside the UI thread and the Tokio runtime.
        conn.runtime.block_on(async {
            let mut tab = match tab {
                Some(tab) => tab,
                None if matches!(
                    channel,
                    PREVIEW_CREATE_TAB_CHANNEL | PREVIEW_NAVIGATE_CHANNEL
                ) =>
                {
                    let mut tab = conn.create(channel).await?;
                    tab.color_scheme = super::theme::scheme(&options);
                    let dark = self.tab_dark(tab.color_scheme);
                    tab.desired_dark.store(dark, std::sync::atomic::Ordering::Release);
                    if let Err(err) = conn.apply_theme(channel, &tab).await {
                        let _ = conn.close(channel, &tab.target).await;
                        return Err(err);
                    }
                    let installed = {
                        let mut state = self.cef.lock();
                        if !state
                            .connection
                            .as_ref()
                            .is_some_and(|c| Arc::ptr_eq(c, &conn))
                            || state.tabs.contains_key(id)
                        {
                            Err(error(channel, "CEF session changed"))
                        } else {
                            state.tabs.insert(id.into(), tab.clone());
                            if state.selected.is_none() {
                                state.selected = Some(id.into());
                                self.surface_pump.lock().select_cef_tab(id);
                            }
                            if state.selected.as_deref() == Some(id) {
                                state.apply(&mut self.surface_pump.lock())
                            } else {
                                Ok(())
                            }
                        }
                    };
                    if let Err(err) = installed {
                        self.remove_cef_tab(&conn, id, &tab);
                        let _ = conn.close(channel, &tab.target).await;
                        return Err(err);
                    }
                    if dark != self.tab_dark(tab.color_scheme) {
                        self.sync_cef_theme();
                    }
                    tab
                }
                _ => return Err(error(channel, "Unknown CEF tab")),
            };
            if channel == PREVIEW_SET_ANNOTATION_SEND_ENABLED_CHANNEL {
                return Ok(Value::Null);
            }
            if channel == PREVIEW_CLOSE_TAB_CHANNEL {
                conn.close(channel, &tab.target).await?;
                self.remove_cef_tab(&conn, id, &tab);
                return Ok(Value::Null);
            }
            if crate::preview_ipc::visible::supports(channel) {
                let operation = crate::preview_ipc::visible::Operation::new(
                    home, self.outbound_tx.lock().clone(), channel, p, options,
                )?;
                let pending = operation.pending();
                let connection = conn.clone();
                conn.runtime.spawn(async move {
                    connection.run_visible(&tab, operation).await;
                });
                return Ok(pending);
            }
            let result = async {
                if channel == PREVIEW_SET_AUDIO_MUTED_CHANNEL {
                    tab.muted = options["audioMuted"] == true;
                    conn.call(channel, Some(&tab.session), "Coop.setAudioMuted",
                        json!({"muted":tab.muted})).await?;
                    let mut state = self.cef.lock();
                    let current = state.tabs.get_mut(id).filter(|t| t.session == tab.session)
                        .ok_or_else(|| error(channel, "CEF session changed"))?;
                    current.muted = tab.muted;
                } else if channel == PREVIEW_SET_COLOR_SCHEME_CHANNEL {
                    tab.color_scheme = super::theme::scheme(&options);
                    {
                        let mut state = self.cef.lock();
                        let current = state.tabs.get_mut(id).filter(|t| Arc::ptr_eq(&t.theme, &tab.theme))
                            .ok_or_else(|| error(channel, "CEF session changed"))?;
                        current.color_scheme = tab.color_scheme;
                        current.desired_dark.store(self.tab_dark(tab.color_scheme), std::sync::atomic::Ordering::Release);
                    }
                    conn.apply_theme(channel, &tab).await?;
                } else if matches!(
                    channel,
                    PREVIEW_CREATE_TAB_CHANNEL
                        | PREVIEW_SET_ZOOM_FACTOR_CHANNEL
                        | PREVIEW_ZOOM_IN_CHANNEL
                        | PREVIEW_ZOOM_OUT_CHANNEL
                        | PREVIEW_RESET_ZOOM_CHANNEL
                ) {
                    conn.apply_zoom(channel, &tab, &options).await?;
                } else {
                    conn.navigate(channel, &tab, options).await?;
                }
                let snapshot = conn.snapshot(channel, &tab, id).await?;
                let state = self.cef.lock();
                if !state
                    .connection
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &conn))
                {
                    return Err(error(channel, "CEF session changed"));
                }
                self.emit_event(PREVIEW_STATE_CHANGE_CHANNEL, &snapshot)?;
                Ok(Value::Null)
            }
            .await;
            if result.is_err() && channel == PREVIEW_CREATE_TAB_CHANNEL {
                self.remove_cef_tab(&conn, id, &tab);
                let _ = conn.close(channel, &tab.target).await;
            }
            result
        })
    }

    fn remove_cef_tab(&self, conn: &Arc<Connection>, id: &str, tab: &Tab) {
        let mut state = self.cef.lock();
        if !state
            .connection
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, conn))
            || !state.tabs.get(id).is_some_and(|t| t.target == tab.target)
        {
            return;
        }
        tab.closed.store(true, std::sync::atomic::Ordering::Release);
        state.tabs.remove(id);
        if state.selected.as_deref() == Some(id) {
            state.selected = None;
            state.client_version = None;
            state.slot = Value::Null;
            conn.layout.send_replace(Some(LayoutCommand::Hide));
            self.surface_pump.lock().select_cef_tab("primary");
        }
    }
}

#[path = "cef_connection.rs"]
mod connection;
