//! CEF CDP session operations (tab lifecycle, navigation, snapshot).
use super::*;

impl Connection {
    pub(super) fn new(pid: u32, runtime: Handle, control: CefControl) -> Self {
        // Coalesce interactive resizes and visibility changes without blocking frame ingestion.
        let (layout, mut rx) = watch::channel::<Option<LayoutCommand>>(None);
        let pipe = control.clone();
        runtime.spawn(async move {
            let mut visible_session: Option<String> = None;
            while rx.changed().await.is_ok() {
                let next = rx.borrow_and_update().clone();
                match next {
                    Some(LayoutCommand::Show { session, config }) => {
                        if let Some(prev) = visible_session.take()
                            && prev != session
                        {
                            let _ = pipe
                                .call(Some(&prev), "Coop.setVisibility", json!({"visible": false}), DEADLINE)
                                .await;
                        }
                        if let Err(err) = pipe
                            .call(Some(&session), "Coop.setSurfaceConfig", config, DEADLINE)
                            .await
                        {
                            tracing::warn!(%err, "CEF surface configuration failed");
                        }
                        if let Err(err) = pipe
                            .call(Some(&session), "Coop.setVisibility", json!({"visible": true}), DEADLINE)
                            .await
                        {
                            tracing::warn!(%err, "CEF visibility resume failed");
                        } else {
                            visible_session = Some(session);
                        }
                    }
                    Some(LayoutCommand::Hide { session }) => {
                        let target = session.or_else(|| visible_session.clone());
                        if let Some(s) = target
                            && let Err(err) = pipe
                                .call(Some(&s), "Coop.setVisibility", json!({"visible": false}), DEADLINE)
                                .await
                        {
                            tracing::debug!(%err, "CEF visibility pause failed");
                        }
                        visible_session = None;
                    }
                    None => {}
                }
            }
        });
        Self { pid, runtime, control, layout }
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
                zoom_factor: 1.0,
                zoom_script_id: Default::default(),
                target: target.into(),
                generation,
                session: session.into(),
                software_requested: false,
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

    pub(super) async fn apply_zoom(&self, channel: &str, tab: &Tab, zoom: f64) -> Result<(), IpcError> {
        let mut script_guard = tab.zoom_script_id.lock().await;
        let session = Some(tab.session.as_str());
        let clamped = if zoom.is_finite() { zoom.clamp(0.25, 5.0) } else { 1.0 };
        let source = format!(
            "(()=>{{const f=()=>{{if(window===top&&document.documentElement)document.documentElement.style.zoom='{clamped}';}};f();addEventListener('DOMContentLoaded',f,{{once:true}});}})()"
        );
        let installed = self
            .call(
                channel,
                session,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": source}),
            )
            .await?;
        if let Some(old_id) = script_guard.take() {
            let _ = self
                .call(
                    channel,
                    session,
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": old_id}),
                )
                .await;
        }
        if let Some(new_id) = installed["identifier"].as_str() {
            *script_guard = Some(new_id.to_owned());
        }
        let immediate = format!(
            "if(window===top&&document.documentElement)document.documentElement.style.zoom='{clamped}';"
        );
        let _ = self
            .call(channel, session, "Runtime.evaluate", json!({"expression": immediate}))
            .await;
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
        Ok(
            json!({"tabId":id,"navStatus":status,"canGoBack":index>0,"canGoForward":index+1<entries.len(),
            "zoomFactor":tab.zoom_factor,"colorScheme":tab.color_scheme,"audioMuted":false,"webContentsId":null,
            "pictureInPicture":false,"controller":"none","audible":false,"capturing":false,"updatedAt":updated}),
        )
    }
}
