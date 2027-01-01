//! CEF CDP session operations (tab lifecycle, navigation, snapshot).
use super::*;
use coop_preview_engine::cdp_transport::TransportError;

// Tab clones share the last acknowledged factor. Serialize relative zoom commands
// with the native call so overlapping commands never start from a stale value.
pub(super) struct Zoom {
    factor: f64,
    legacy_script_id: Option<String>,
}

impl Zoom {
    fn requested(&self, channel: &str, options: &Value) -> f64 {
        match channel {
            PREVIEW_ZOOM_IN_CHANNEL | PREVIEW_ZOOM_OUT_CHANNEL => {
                let level = (self.factor.log(1.2) * 2.0).round() / 2.0;
                let delta = if channel == PREVIEW_ZOOM_IN_CHANNEL {
                    0.5
                } else {
                    -0.5
                };
                1.2_f64.powf((level + delta).clamp(-5.0, 8.0))
            }
            PREVIEW_RESET_ZOOM_CHANNEL => 1.0,
            _ => options["zoomFactor"]
                .as_f64()
                .unwrap_or(1.0)
                .clamp(0.25, 5.0),
        }
    }
}

fn method_not_found(err: &TransportError) -> bool {
    matches!(err, TransportError::Protocol(details) if details["code"] == -32601)
}

async fn pause_surface(
    pipe: &CefControl,
    session: &str,
    closed: &std::sync::atomic::AtomicBool,
    layout: &watch::Receiver<Option<LayoutCommand>>,
) -> bool {
    use std::sync::atomic::Ordering;

    // The transport exposes try_send but no capacity notification. Back off only
    // while this hide is outstanding. Busy means nothing was queued.
    let mut delay = Duration::from_millis(25);
    let mut retries = 3;
    let mut changes = layout.clone();
    while !closed.load(Ordering::Acquire) {
        let Err(err) = pipe
            .call(
                Some(session),
                "Coop.setVisibility",
                json!({"visible":false}),
                DEADLINE,
            )
            .await
        else {
            return true;
        };
        match &err {
            TransportError::Busy => {}
            TransportError::Timeout | TransportError::Protocol(_) | TransportError::Io(_)
                if retries > 0 && !method_not_found(&err) =>
            {
                retries -= 1;
            }
            _ => {
                tracing::warn!(%err, "CEF visibility pause failed");
                return false;
            }
        }
        // Leave new layouts unread for the owner, including same-tab restores.
        if tokio::time::timeout(delay, changes.changed()).await.is_ok() {
            return false;
        }
        delay = (delay * 2).min(Duration::from_secs(1));
    }
    true
}

impl Connection {
    pub(super) fn new(pid: u32, runtime: Handle, control: CefControl) -> Self {
        // Coalesce interactive resizes and visibility changes without blocking frame ingestion.
        let (layout, mut rx) = watch::channel::<Option<LayoutCommand>>(None);
        let pipe = control.clone();
        runtime.spawn(async move {
            use std::sync::atomic::{AtomicBool, Ordering};
            // One DComp slot. A timeout may mean the sidecar applied a command
            // but lost the reply, so retain the old target until hide/close.
            let mut visible: Option<(String, Arc<AtomicBool>)> = None;
            let mut uncertain = false;
            while rx.changed().await.is_ok() {
                let next = rx.borrow_and_update().clone();
                let desired = match &next {
                    Some(LayoutCommand::Show { session, .. }) => Some(session),
                    _ => None,
                };
                if let Some((old, closed)) = &visible
                    && (uncertain || desired != Some(old))
                {
                    if !pause_surface(&pipe, old, closed, &rx).await {
                        // Hide may have taken effect even if its reply was lost.
                        uncertain = true;
                        continue;
                    }
                    visible = None;
                    uncertain = false;
                }
                let Some(LayoutCommand::Show { session, config, closed }) = next else {
                    continue;
                };
                if closed.load(Ordering::Acquire) || !matches!(rx.has_changed(), Ok(false)) {
                    continue;
                }
                if let Err(err) = pipe.call(Some(&session), "Coop.setSurfaceConfig",
                    config, DEADLINE).await
                {
                    tracing::warn!(%err, "CEF surface configuration failed");
                    continue;
                }
                if visible.is_some() || closed.load(Ordering::Acquire)
                    || !matches!(rx.has_changed(), Ok(false)) {
                    continue;
                }
                if let Err(err) = pipe.call(Some(&session), "Coop.setVisibility",
                    json!({"visible":true}), DEADLINE).await
                {
                    tracing::warn!(%err, "CEF visibility resume failed");
                    if pause_surface(&pipe, &session, &closed, &rx).await {
                        continue;
                    }
                    uncertain = true;
                }
                visible = Some((session, closed));
            }
        });
        Self { pid, runtime, control, layout }
    }

    pub(super) async fn run_visible(
        &self, tab: &Tab, mut operation: crate::preview_ipc::visible::Operation,
    ) {
        let (mut method, mut params) = operation.start();
        let result = loop {
            if tab.closed.load(std::sync::atomic::Ordering::Acquire) { break Value::Null; }
            let timeout = if method == "Runtime.evaluate" && operation.channel == PREVIEW_PICK_ELEMENT_CHANNEL {
                coop_preview_engine::picker::TIMEOUT
            } else {
                DEADLINE
            };
            let Ok(result) = self.control.call(Some(&tab.session), method, params, timeout).await else {
                break Value::Null;
            };
            let Some(next) = operation.next(method, &result) else { break result };
            (method, params) = next;
        };
        if operation.channel == PREVIEW_CAPTURE_SCREENSHOT_CHANNEL {
            self.runtime.spawn_blocking(move || operation.finish(result));
        } else {
            operation.finish(result);
        }
    }

    pub(super) async fn call(
        &self,
        channel: &str,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Reply {
        self.control
            .call(session, method, params, DEADLINE)
            .await
            .map_err(|_| error(channel, &format!("CEF {method} failed")))
    }

    pub(super) async fn create(&self, channel: &str) -> Result<Tab, IpcError> {
        let reply = self
            .call(
                channel,
                None,
                "Target.createTarget",
                json!({"url":"about:blank"}),
            )
            .await?;
        let target = reply["targetId"]
            .as_str()
            .ok_or_else(|| error(channel, "Missing CEF target"))?;
        let result = async {
            let generation = target
                .strip_prefix("target-")
                .and_then(|n| n.parse::<u64>().ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| error(channel, "Invalid CEF target"))?;
            let attached = self
                .call(
                    channel,
                    None,
                    "Target.attachToTarget",
                    json!({"targetId":target,"flatten":true}),
                )
                .await?;
            let session = attached["sessionId"]
                .as_str()
                .ok_or_else(|| error(channel, "Missing CEF session"))?;
            self.call(channel, Some(session), "Page.enable", json!({}))
                .await?;
            Ok(Tab {
                color_scheme: "system",
                theme: Default::default(),
                desired_dark: Default::default(),
                zoom: Arc::new(tokio::sync::Mutex::new(Zoom {
                    factor: 1.0,
                    legacy_script_id: None,
                })),
                target: target.into(),
                generation,
                session: session.into(),
                software_requested: false,
                closed: Default::default(),
                muted: false,
            })
        }
        .await;
        if result.is_err() {
            let _ = self.close(channel, target).await;
        }
        result
    }

    pub(super) async fn close(&self, channel: &str, target: &str) -> Reply {
        self.call(
            channel,
            None,
            "Target.closeTarget",
            json!({"targetId":target}),
        )
        .await
    }

    pub(super) async fn apply_theme(&self, channel: &str, tab: &Tab) -> Result<(), IpcError> {
        // A host change and an explicit tab override can overlap across the two CDP calls.
        let _guard = tab.theme.lock().await;
        let dark = tab.desired_dark.load(std::sync::atomic::Ordering::Acquire);
        let session = Some(tab.session.as_str());
        let (r, g, b) = if dark { (24, 24, 27) } else { (248, 248, 249) };
        self.call(channel, session, "Emulation.setDefaultBackgroundColorOverride",
            json!({"color":{"r":r,"g":g,"b":b,"a":1}})).await?;
        self.call(channel, session, "Emulation.setEmulatedMedia",
            json!({"features":[{"name":"prefers-color-scheme","value":if dark {"dark"} else {"light"}}]})).await?;
        Ok(())
    }

    pub(super) async fn apply_zoom(
        &self,
        channel: &str,
        tab: &Tab,
        options: &Value,
    ) -> Result<(), IpcError> {
        let mut zoom = tab.zoom.lock().await;
        let factor = zoom.requested(channel, options);
        if channel == PREVIEW_CREATE_TAB_CHANNEL && factor == 1.0 {
            return Ok(());
        }
        // CEF reapplies the level on main-frame navigation and browser recreation.
        // Only old sidecars explicitly rejecting the method need a document script.
        if zoom.legacy_script_id.is_none() {
            match self
                .control
                .call(
                    Some(&tab.session),
                    "Coop.setZoomFactor",
                    json!({"zoomFactor": factor}),
                    DEADLINE,
                )
                .await
            {
                Ok(_) => {
                    zoom.factor = factor;
                    return Ok(());
                }
                Err(err) if method_not_found(&err) => {
                    tracing::debug!(
                        "Using legacy CEF zoom for a sidecar without Coop.setZoomFactor"
                    );
                }
                Err(_) => return Err(error(channel, "CEF Coop.setZoomFactor failed")),
            }
        }
        let session = Some(tab.session.as_str());
        let source = format!(
            "(()=>{{const f=()=>{{if(window===top&&document.documentElement)document.documentElement.style.zoom='{factor}';}};f();addEventListener('DOMContentLoaded',f,{{once:true}});}})()"
        );
        let installed = self
            .call(
                channel,
                session,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": source}),
            )
            .await?;
        let script_id = installed["identifier"]
            .as_str()
            .ok_or_else(|| error(channel, "Missing CEF zoom script identifier"))?;
        let immediate = format!(
            "if(window===top&&document.documentElement)document.documentElement.style.zoom='{factor}';"
        );
        let applied = self
            .call(
                channel,
                session,
                "Runtime.evaluate",
                json!({"expression": immediate}),
            )
            .await;
        if !applied.is_ok_and(|result| result.get("exceptionDetails").is_none()) {
            let _ = self
                .call(
                    channel,
                    session,
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier":script_id}),
                )
                .await;
            return Err(error(channel, "CEF legacy zoom failed"));
        }
        if let Some(old_id) = zoom.legacy_script_id.replace(script_id.to_owned()) {
            let _ = self
                .call(
                    channel,
                    session,
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": old_id}),
                )
                .await;
        }
        zoom.factor = factor;
        Ok(())
    }

    pub(super) async fn navigate(&self, channel: &str, tab: &Tab, options: Value) -> Result<(), IpcError> {
        let session = Some(tab.session.as_str());
        let (method, params) = match channel {
            PREVIEW_STOP_LOADING_CHANNEL => {
                self.call(channel, session, "Page.stopLoading", json!({}))
                    .await?;
                return Ok(());
            }
            PREVIEW_NAVIGATE_CHANNEL => ("Page.navigate", options),
            PREVIEW_GO_BACK_CHANNEL | PREVIEW_GO_FORWARD_CHANNEL => {
                let history = self
                    .call(channel, session, "Page.getNavigationHistory", json!({}))
                    .await?;
                let current = history["currentIndex"]
                    .as_u64()
                    .ok_or_else(|| error(channel, "Invalid history"))?
                    as usize;
                let next = if channel == PREVIEW_GO_BACK_CHANNEL {
                    current.checked_sub(1)
                } else {
                    current.checked_add(1)
                };
                let Some(entry) = next.and_then(|n| history["entries"].get(n)) else {
                    return Ok(());
                };
                (
                    "Page.navigateToHistoryEntry",
                    json!({"entryId":entry["id"]}),
                )
            }
            _ => (
                "Page.reload",
                json!({"ignoreCache":channel == PREVIEW_HARD_RELOAD_CHANNEL}),
            ),
        };
        let mut events = self
            .control
            .events(session)
            .map_err(|_| error(channel, "CEF disconnected"))?;
        let response = self.call(channel, session, method, params).await?;
        if response.get("errorText").is_some() {
            return Err(error(channel, "Navigation failed"));
        }
        let loaded = tokio::time::timeout(Duration::from_secs(12), async {
            while let Ok(event) = events.recv().await {
                if let Some("Page.loadEventFired" | "Page.navigatedWithinDocument") =
                    event["method"].as_str()
                {
                    return true;
                }
            }
            false
        })
        .await;
        if !matches!(loaded, Ok(true)) {
            let _ = self
                .call(channel, session, "Page.stopLoading", json!({}))
                .await;
            return Err(error(channel, "CEF navigation interrupted or timed out"));
        }
        Ok(())
    }

    pub(super) async fn snapshot(&self, channel: &str, tab: &Tab, id: &str) -> Reply {
        let session = Some(tab.session.as_str());
        let history = self
            .call(channel, session, "Page.getNavigationHistory", json!({}))
            .await?;
        let index = history["currentIndex"]
            .as_u64()
            .ok_or_else(|| error(channel, "Invalid history"))? as usize;
        let entries = history["entries"]
            .as_array()
            .ok_or_else(|| error(channel, "Invalid history"))?;
        let entry = entries
            .get(index)
            .ok_or_else(|| error(channel, "Invalid history entry"))?;
        let status = if entry["url"] == "about:blank" {
            json!({"kind":"Idle"})
        } else {
            let title: String = entry["title"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(512)
                .collect();
            json!({"kind":"Success","url":entry["url"],"title":title})
        };
        let time = self
            .call(
                channel,
                session,
                "Runtime.evaluate",
                json!({"expression":"new Date().toISOString()", "returnByValue":true}),
            )
            .await?;
        let updated = time["result"]["value"]
            .as_str()
            .ok_or_else(|| error(channel, "Missing CEF timestamp"))?;
        let zoom_factor = tab.zoom.lock().await.factor;
        Ok(
            json!({"tabId":id,"navStatus":status,"canGoBack":index>0,"canGoForward":index+1<entries.len(),
            "zoomFactor":zoom_factor,"colorScheme":tab.color_scheme,"audioMuted":tab.muted,"webContentsId":null,
            "pictureInPicture":false,"controller":"none","audible":false,"capturing":false,"updatedAt":updated}),
        )
    }
}

#[cfg(test)]
#[path = "cef_connection_tests.rs"]
mod visibility_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_uses_the_acknowledged_factor_for_steps_and_reset() {
        let mut zoom = Zoom {
            factor: 1.0,
            legacy_script_id: None,
        };
        let empty = json!({});
        assert_eq!(zoom.requested(PREVIEW_CREATE_TAB_CHANNEL, &empty), 1.0);
        let configured = json!({"zoomFactor": 1.5});
        assert_eq!(zoom.requested(PREVIEW_CREATE_TAB_CHANNEL, &configured), 1.5);
        assert_eq!(
            zoom.requested(PREVIEW_SET_ZOOM_FACTOR_CHANNEL, &configured),
            1.5
        );
        zoom.factor = zoom.requested(PREVIEW_ZOOM_IN_CHANNEL, &empty);
        assert!((zoom.factor - 1.2_f64.sqrt()).abs() < 1e-10);
        assert_eq!(zoom.requested(PREVIEW_ZOOM_OUT_CHANNEL, &empty), 1.0);
        assert_eq!(zoom.requested(PREVIEW_RESET_ZOOM_CHANNEL, &configured), 1.0);
    }

    #[test]
    fn only_method_not_found_selects_legacy_zoom() {
        assert!(method_not_found(&TransportError::Protocol(
            json!({"code":-32601})
        )));
        for err in [
            TransportError::Protocol(json!({"code":-32602})),
            TransportError::Protocol(json!({"code":-32001})),
            TransportError::Timeout,
            TransportError::Closed,
            TransportError::Busy,
        ] {
            assert!(!method_not_found(&err));
        }
    }
}
