//! Each worker owns a single page. Only the page DOM and user expressions run in the renderer.
use super::*;
use coop_process_guard::BrowserPipe;
use std::{
    collections::{HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
mod actions;
mod cef;
mod events;
mod recording;
mod snapshot;

pub(super) type Outcome = Result<Value, &'static str>;
fn now() -> String {
    crate::auth_schema::format_unix_secs_rfc3339(unix_now_secs())
}
fn timeout(a: &Value) -> Duration {
    Duration::from_millis(a["timeoutMs"].as_u64().unwrap_or(15000).clamp(1, 60000))
}

struct Profile(PathBuf);
impl Profile {
    fn create() -> Result<Self, &'static str> {
        let root =
            std::env::temp_dir().join(format!("coop-preview-{}", crate::auth::random_hex(16)));
        if !root.is_absolute() {
            return Err("Invalid temporary directory");
        }
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            let mut private = builder;
            std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
            private
        };
        builder
            .create(&root)
            .map_err(|_| "Cannot create private preview directory")?;
        let profile = Self(root);
        fs::create_dir(profile.downloads()).map_err(|_| "Cannot create download directory")?;
        Ok(profile)
    }
    fn downloads(&self) -> PathBuf {
        self.0.join("downloads")
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        for delay in [0, 30, 150, 500] {
            if delay != 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }
            match fs::remove_dir_all(&self.0) {
                Ok(()) => return,
                Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 145)) => continue,
                Err(_) => break,
            }
        }
        tracing::warn!("Could not remove temporary browser profile");
    }
}

enum Engine {
    Chromium(Box<BrowserPipe>),
    Cef(Box<cef::Sidecar>),
}

impl Engine {
    fn launch(root: &Path, extensions: &Path) -> Result<Self, &'static str> {
        #[cfg(test)]
        if std::env::var_os("COOP_TEST_PREVIEW_RUNTIME").is_some_and(|v| v == "cef") {
            return cef::Sidecar::launch(root, extensions)
                .map(Box::new)
                .map(Self::Cef);
        }
        match BrowserPipe::launch(&root.join("browser"), 1280, 800) {
            Ok(pipe) => Ok(Self::Chromium(Box::new(pipe))),
            Err(_) => cef::Sidecar::launch(root, extensions)
                .map(Box::new)
                .map(Self::Cef),
        }
    }
}

pub(super) struct Controller {
    engine: Engine,
    recording: Option<recording::Recording>,
    profile: Profile,
    events: broadcast::Sender<Arc<Value>>,
    stop: CancellationToken,
    viewport: Value,
    setting: Value,
    scheme: Value,
    zoom: Value,
    dialog: Value,
    chooser: Value,
    downloads: HashMap<String, Value>,
    origins: HashSet<String>,
    requests: HashMap<String, String>,
    logs: VecDeque<Value>,
    network: VecDeque<Value>,
    stream: Option<events::Stream>,
    pointer: (f64, f64),
}
impl Controller {
    pub(super) fn launch(
        events: broadcast::Sender<Arc<Value>>,
        stop: CancellationToken,
        extensions: &Path,
    ) -> Result<Self, &'static str> {
        let profile = Profile::create()?;
        let engine = Engine::launch(&profile.0, extensions)?;
        let mut page = Self {
            engine,
            recording: None,
            profile,
            events,
            stop,
            viewport: json!({"width":1280,"height":800}),
            setting: json!({"_tag":"fill"}),
            scheme: json!("system"),
            zoom: json!(1),
            dialog: Value::Null,
            chooser: Value::Null,
            downloads: HashMap::new(),
            origins: HashSet::new(),
            requests: HashMap::new(),
            logs: VecDeque::new(),
            network: VecDeque::new(),
            stream: None,
            pointer: (0., 0.),
        };
        for cmd in ["Page.enable", "Runtime.enable", "Network.enable"] {
            page.call(cmd, json!({}))?;
        }
        page.call(
            "Page.setInterceptFileChooserDialog",
            json!({"enabled":true}),
        )?;
        let _ = page.call(
            "Browser.setDownloadBehavior",
            json!({"behavior":"allowAndName","eventsEnabled":true,
            "downloadPath":page.profile.downloads()}),
        );
        page.status()?;
        Ok(page)
    }

    pub(super) fn call(&mut self, method: &str, params: Value) -> Outcome {
        if self.stop.is_cancelled() {
            return Err("Browser closed");
        }
        let result = match &mut self.engine {
            Engine::Chromium(pipe) => pipe.call(method, params),
            Engine::Cef(sidecar) => sidecar.call(method, params),
        };
        result.map_err(|error| {
            tracing::debug!(method, "Preview command failed");
            if error.contains("disconnected")
                || error.contains("connection closed")
                || error.contains("closed channel")
            {
                self.stop.cancel();
            }
            "Browser command failed"
        })
    }
    fn send(&self, event: Value) {
        let _ = self.events.send(Arc::new(event));
    }
    pub(super) fn interval(&self) -> Duration {
        Duration::from_millis(if self.stream.is_some() {
            20
        } else if self.recording.is_some() {
            50
        } else {
            200
        })
    }
    pub(super) fn pump(&mut self) {
        self.drain();
        self.record_frame();
    }
    fn status(&mut self) -> Outcome {
        let history = self.call("Page.getNavigationHistory", json!({}))?;
        let i = history["currentIndex"]
            .as_u64()
            .ok_or("Browser history unavailable")? as usize;
        let entries = history["entries"]
            .as_array()
            .ok_or("Browser history unavailable")?;
        let item = entries.get(i).ok_or("Browser page unavailable")?;
        self.drain();
        let chooser = if self.chooser.is_null() {
            Value::Null
        } else {
            json!({"multiple":self.chooser["multiple"],"accept":self.chooser["accept"]})
        };
        Ok(
            json!({"available":true,"visible":false,"url":item["url"],"title":item["title"],"loading":false,
            "viewport":self.viewport,"viewportSetting":self.setting,"colorScheme":self.scheme,"zoomFactor":self.zoom,
            "canGoBack":i>0,"canGoForward":i+1<entries.len(),"dialog":self.dialog,"fileChooser":chooser}),
        )
    }
    fn resize(&mut self, width: u64, height: u64, setting: &Value) -> Outcome {
        if !(1..=3840).contains(&width)
            || !(1..=4096).contains(&height)
            || width * height > 3840 * 2160
        {
            return Err("Invalid viewport");
        }
        if matches!(self.engine, Engine::Cef(_)) {
            self.call(
                "Coop.resize",
                json!({"width":width,"height":height,"scaleFactor":1}),
            )?;
        }
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":width,"height":height,"mobile":false,"deviceScaleFactor":1}),
        )?;
        self.viewport = json!({"width":width,"height":height});
        self.setting = if setting.is_null() {
            json!({"_tag":"freeform","width":width,"height":height})
        } else {
            setting.clone()
        };
        self.send(json!({"type":"viewport","width":width,"height":height}));
        Ok(self.viewport.clone())
    }
    fn appearance(&mut self, scheme: &str) -> Outcome {
        let features = match scheme {
            "dark" | "light" => json!([{"name":"prefers-color-scheme","value":scheme}]),
            "system" => json!([]),
            _ => return Err("Invalid color scheme"),
        };
        self.call("Emulation.setEmulatedMedia", json!({"features":features}))?;
        self.scheme = json!(scheme);
        Ok(json!({}))
    }
    pub(super) fn invoke(&mut self, op: &str, mut a: Value) -> Outcome {
        match op {
            "status" => self.status(),
            "navigate" => {
                let nav = self.call("Page.navigate", json!({"url":a["url"]}))?;
                if nav["errorText"].is_string() {
                    return Err("Navigation failed");
                }
                if let Some(loader) = nav["loaderId"].as_str() {
                    self.until(timeout(&a), |page| {
                        let tree = page.call("Page.getFrameTree", json!({}))?;
                        if tree["frameTree"]["frame"]["loaderId"] != loader {
                            return Ok(false);
                        }
                        Ok(a["readiness"] == "none"
                            || page.ready(a["readiness"] == "domContentLoaded"))
                    })?;
                }
                self.status()
            }
            "history" => {
                let history = self.call("Page.getNavigationHistory", json!({}))?;
                let i = history["currentIndex"].as_i64().ok_or("No history")?
                    + a["delta"].as_i64().ok_or("Missing delta")?;
                let id = history["entries"][i as usize]["id"]
                    .as_i64()
                    .ok_or("No history entry")?;
                self.call("Page.navigateToHistoryEntry", json!({"entryId":id}))
            }
            "reload" => self.call("Page.reload", json!({"ignoreCache":a["ignoreCache"]==true})),
            "stopLoading" => self.call("Page.stopLoading", json!({})),
            "resize" => self.resize(
                a["width"].as_u64().unwrap_or(0),
                a["height"].as_u64().unwrap_or(0),
                &a["setting"],
            ),
            "appearance" => self.appearance(a["colorScheme"].as_str().unwrap_or("system")),
            "adjust" | "clearProfile" => {
                if op == "clearProfile" || a["clear"] == "cache" {
                    self.call("Network.clearBrowserCache", json!({}))?;
                }
                if op == "clearProfile" || a["clear"] == "cookies" {
                    self.call("Network.clearBrowserCookies", json!({}))?;
                }
                if op == "clearProfile" {
                    for origin in self.origins.clone() {
                        self.call(
                            "Storage.clearDataForOrigin",
                            json!({"origin":origin,"storageTypes":"all"}),
                        )?;
                    }
                }
                if a["zoomFactor"].is_number() {
                    self.call(
                        "Emulation.setPageScaleFactor",
                        json!({"pageScaleFactor":a["zoomFactor"]}),
                    )?;
                    self.zoom = a["zoomFactor"].take();
                }
                if a["hardReload"] == true {
                    self.call("Page.reload", json!({"ignoreCache":true}))?;
                }
                Ok(json!({}))
            }
            "dialog" => {
                if self.dialog.is_null() {
                    return Err("No active dialog");
                }
                let mut params = json!({"accept":a["accept"]==true});
                if a["promptText"].is_string() {
                    params["promptText"] = a["promptText"].take();
                }
                self.call("Page.handleJavaScriptDialog", params)?;
                self.set_dialog(Value::Null);
                self.status()
            }
            "evaluate" => {
                let value = self.evaluate(
                    a["expression"].as_str().ok_or("Missing expression")?,
                    timeout(&a),
                )?;
                if value.to_string().len() > 65536 {
                    return Err("Evaluation result too large");
                }
                Ok(json!({"value":value}))
            }
            "snapshot" => self.snapshot(&a),
            "html" => self.html(&a),
            "act" => self.action(&a),
            "wait" => self.wait(&a),
            "probe" => self.probe(&a),
            "mouse" => self.call("Input.dispatchMouseEvent", a),
            "key" => self.call("Input.dispatchKeyEvent", a),
            "text" => {
                let text = a["text"]
                    .as_str()
                    .unwrap_or_default()
                    .chars()
                    .take(10000)
                    .collect::<String>();
                self.call("Input.insertText", json!({"text":text}))
            }
            "record" => self.record(),
            "finish" => self.recording.take().ok_or("No recording")?.finish(),
            "stream" => self.start_stream(a),
            "stopStream" => self.stop_stream(),
            "ack" => self.ack(),
            "upload" => self.upload(&a),
            "download" => Ok(a["id"]
                .as_str()
                .and_then(|id| self.downloads.get(id))
                .filter(|v| v["path"].is_string())
                .cloned()
                .unwrap_or_default()),
            _ => Err("Unsupported preview operation"),
        }
    }
}
