use super::*;
use super::{process::Profile, recording::Recording, settings::Settings};
use coop_process_guard::BrowserPipe;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const WORLD: &str = "coop-desktop-preview";
const ZOOM: [f64; 17] = [
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 2.5, 3., 4., 5.,
];

pub(super) struct Page {
    pipe: BrowserPipe,
    _profile: Profile,
    home: PathBuf,
    settings: Settings,
    script: Option<String>,
    recording: Option<Recording>,
    stop: Arc<AtomicBool>,
    zoom: f64,
    scheme: String,
    muted: bool,
    started: bool,
    crashed: bool,
}

impl Page {
    pub(super) fn picker_call(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value, &'static str> {
        if self.disconnected() {
            return Err("Preview browser disconnected");
        }
        self.pipe
            .call(method, params)
            .map_err(|_| "Picker operation failed")
    }

    pub(super) fn launch(
        home: &Path,
        settings: Settings,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let (pipe, profile) = Profile::launch(home, |pipe| {
            pipe.call("Page.enable", json!({}))?;
            pipe.call("Runtime.enable", json!({}))?;
            pipe.call(
                "Runtime.addBinding",
                json!({"name":"coopPreviewShortcut","executionContextName":WORLD}),
            )?;
            pipe.call("Browser.setDownloadBehavior", json!({"behavior":"deny"}))?;
            Ok(())
        })?;
        Ok(Self {
            pipe,
            _profile: profile,
            home: home.to_owned(),
            settings,
            script: None,
            recording: None,
            stop,
            zoom: 1.,
            scheme: "system".into(),
            muted: false,
            started: false,
            crashed: false,
        })
    }

    pub(super) fn connected(&mut self) -> bool {
        !self.disconnected() && self.pipe.call("Browser.getVersion", json!({})).is_ok()
    }

    pub(super) fn wake_on_events(&mut self) {
        self.pipe.set_event_waker(std::thread::current());
    }

    pub(super) fn disconnected(&self) -> bool {
        self.crashed || self.pipe.is_disconnected()
    }

    pub(super) fn wait_for_events(&self, timeout: Option<Duration>) {
        // A synchronous CDP call while draining may consume a wake token.
        // Recheck the inbox before sleeping on the next event or tab request.
        if self.pipe.has_pending_events() || self.disconnected() {
            return;
        }
        match timeout {
            Some(delay) => std::thread::park_timeout(delay),
            None => std::thread::park(),
        }
    }

    pub(super) fn events(&mut self, frame: Option<&Value>) -> bool {
        let mut loaded = false;
        for event in self.pipe.drain_events() {
            let p = &event["params"];
            match event["method"].as_str() {
                Some("Page.screencastFrame") => {
                    if let Some(recording) = &mut self.recording {
                        recording.frame(&mut self.pipe, p);
                    }
                }
                Some("Runtime.bindingCalled") => self.settings.forward(p),
                Some("Page.frameStoppedLoading" | "Page.navigatedWithinDocument")
                    if frame == p.get("frameId") && frame.is_some() =>
                {
                    loaded = true
                }
                Some("Inspector.targetCrashed") => self.crashed = true,
                _ => {}
            }
        }
        loaded
    }

    fn frame(&mut self) -> Result<Value, String> {
        let mut tree = self.pipe.call("Page.getFrameTree", json!({}))?;
        Ok(tree["frameTree"]["frame"]["id"].take())
    }

    fn isolated(&mut self, expression: String) -> Result<Value, String> {
        let frame = self.frame()?;
        let world = self.pipe.call(
            "Page.createIsolatedWorld",
            json!({"frameId":frame,"worldName":WORLD}),
        )?;
        let mut reply=self.pipe.call("Runtime.evaluate",json!({
            "contextId":world["executionContextId"],"returnByValue":true,"timeout":2000,"expression":expression
        }))?;
        if reply.get("exceptionDetails").is_some() {
            return Err("Preview context lost".into());
        }
        Ok(reply["result"]["value"].take())
    }

    fn display(&mut self) -> Result<(), String> {
        let features = if self.scheme == "system" {
            json!([])
        } else {
            json!([{"name":"prefers-color-scheme","value":self.scheme}])
        };
        self.pipe
            .call("Emulation.setEmulatedMedia", json!({"features":features}))?;
        let source = self.settings.script(self.zoom, self.muted);
        let installed = self.pipe.call(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"worldName":WORLD,"source":source}),
        )?;
        let id = installed["identifier"]
            .as_str()
            .ok_or("No preview script id")?;
        if let Some(old) = self.script.replace(id.to_owned()) {
            self.pipe.call(
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({"identifier":old}),
            )?;
        }
        self.isolated(source)?;
        Ok(())
    }

    fn navigate(&mut self, channel: &str, p: &Value) -> Result<(), String> {
        let frame = self.frame()?;
        self.events(None);
        let (method, params) = match channel {
            PREVIEW_NAVIGATE_CHANNEL => ("Page.navigate", json!({"url":p["url"]})),
            PREVIEW_GO_BACK_CHANNEL | PREVIEW_GO_FORWARD_CHANNEL => {
                let history = self.pipe.call("Page.getNavigationHistory", json!({}))?;
                let current = history["currentIndex"].as_u64().ok_or("No history")? as usize;
                let target = if channel == PREVIEW_GO_BACK_CHANNEL {
                    current.checked_sub(1)
                } else {
                    current.checked_add(1)
                };
                let Some(entry) = target.and_then(|i| history["entries"].get(i)) else {
                    return Ok(());
                };
                (
                    "Page.navigateToHistoryEntry",
                    json!({"entryId":entry["id"]}),
                )
            }
            _ => (
                "Page.reload",
                json!({"ignoreCache":channel==PREVIEW_HARD_RELOAD_CHANNEL}),
            ),
        };
        let response = self.pipe.call(method, params)?;
        if response.get("errorText").is_some() {
            return Err("Navigation failed".into());
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        while !self.events(Some(&frame)) {
            if self.disconnected() {
                return Err("Preview browser disconnected".into());
            }
            if self.stop.load(Ordering::Acquire) {
                self.pipe.call("Page.stopLoading", json!({}))?;
                break;
            }
            if Instant::now() >= deadline {
                self.pipe.call("Page.stopLoading", json!({}))?;
                return Err("Navigation timed out".into());
            }
            self.wait_for_events(Some(deadline.saturating_duration_since(Instant::now())));
        }
        self.started = true;
        Ok(())
    }

    fn state(&mut self) -> Result<Value, String> {
        let history = self.pipe.call("Page.getNavigationHistory", json!({}))?;
        let current = history["currentIndex"].as_u64().ok_or("No history")? as usize;
        let entries = history["entries"].as_array().ok_or("No entries")?;
        let entry = entries.get(current).ok_or("Invalid history")?;
        let status = if self.started {
            let title = entry["title"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(512)
                .collect::<String>();
            json!({"kind":"Success","url":entry["url"],"title":title})
        } else {
            json!({"kind":"Idle"})
        };
        let meta=self.isolated(r#"({updatedAt:new Date().toISOString(),audible:Array.from(document.querySelectorAll('audio,video')).some(el=>!el.paused&&!el.ended)})"#.into())?;
        Ok(
            json!({"navStatus":status,"canGoBack":current>0,"canGoForward":current+1<entries.len(),
            "zoomFactor":self.zoom,"colorScheme":self.scheme,"audioMuted":self.muted,
            "webContentsId":null,"pictureInPicture":false,"controller":"none",
            "audible":meta["audible"],"capturing":self.recording.is_some(),"updatedAt":meta["updatedAt"]}),
        )
    }

    pub(super) fn invoke(&mut self, channel: &str, p: Value) -> Result<Value, String> {
        let mut result = Value::Null;
        match channel {
            PREVIEW_CREATE_TAB_CHANNEL
            | PREVIEW_SET_COLOR_SCHEME_CHANNEL
            | PREVIEW_SET_ZOOM_FACTOR_CHANNEL
            | PREVIEW_SET_AUDIO_MUTED_CHANNEL
            | PREVIEW_ZOOM_IN_CHANNEL
            | PREVIEW_ZOOM_OUT_CHANNEL
            | PREVIEW_RESET_ZOOM_CHANNEL => {
                if let Some(scheme) = p["colorScheme"].as_str() {
                    self.scheme = scheme.into();
                }
                self.muted = p["audioMuted"].as_bool().unwrap_or(self.muted);
                self.zoom = match channel {
                    PREVIEW_ZOOM_IN_CHANNEL => {
                        ZOOM.into_iter().find(|&n| n > self.zoom).unwrap_or(5.)
                    }
                    PREVIEW_ZOOM_OUT_CHANNEL => ZOOM
                        .into_iter()
                        .rev()
                        .find(|&n| n < self.zoom)
                        .unwrap_or(0.25),
                    PREVIEW_RESET_ZOOM_CHANNEL => 1.,
                    _ => p["zoomFactor"].as_f64().unwrap_or(self.zoom),
                };
                self.display()?;
            }
            PREVIEW_SET_FORWARDED_SHORTCUTS_CHANNEL | PREVIEW_SET_ANNOTATION_THEME_CHANNEL => {
                self.settings.update(channel, p);
                self.display()?;
                return Ok(Value::Null);
            }
            PREVIEW_NAVIGATE_CHANNEL
            | PREVIEW_GO_BACK_CHANNEL
            | PREVIEW_GO_FORWARD_CHANNEL
            | PREVIEW_REFRESH_CHANNEL
            | PREVIEW_HARD_RELOAD_CHANNEL => self.navigate(channel, &p)?,
            PREVIEW_STOP_LOADING_CHANNEL => {
                self.stop.store(false, Ordering::Release);
                self.pipe.call("Page.stopLoading", json!({}))?;
            }
            PREVIEW_FIND_IN_PAGE_CHANNEL | PREVIEW_STOP_FIND_IN_PAGE_CHANNEL => {
                result = self.isolated(format!("({FIND})({p})"))?
            }
            PREVIEW_CAPTURE_SCREENSHOT_CHANNEL => {
                match self
                    .pipe
                    .call("Page.captureScreenshot", json!({"format":"png"}))
                {
                    Ok(mut shot) => result = shot["data"].take(),
                    Err(e) => {
                        return Ok(
                            json!({"failure":if e.contains("timed out"){"capture-timeout"}else{"capture-failed"}}),
                        );
                    }
                }
            }
            PREVIEW_RECORDING_START_CHANNEL => {
                if self.recording.is_some() {
                    return Ok(json!({"failure":"recording-conflict"}));
                }
                let Ok(recording) = Recording::start(&self.home, &mut self.pipe, &p) else {
                    return Ok(json!({"failure":"capture-unavailable"}));
                };
                self.recording = Some(recording);
            }
            PREVIEW_RECORDING_STOP_CHANNEL => {
                self.events(None);
                let recording = self.recording.take().ok_or("Not recording")?;
                result = recording
                    .finish(&mut self.pipe, p["discard"] == true)
                    .unwrap_or_else(|_| json!({"failed":true}));
            }
            _ => return Err("Unsupported preview command".into()),
        }
        let state = self.state();
        if state.is_err()
            && channel == PREVIEW_RECORDING_START_CHANNEL
            && let Some(recording) = self.recording.take()
        {
            let _ = recording.finish(&mut self.pipe, true);
        }
        let mut response = json!({"state":state?});
        response["result"] = result;
        Ok(response)
    }
}

pub(crate) const FIND: &str = r#"function find({text,forward,newSession}) {
  const selection=getSelection();
  selection.removeAllRanges();
  if (!text) {
    globalThis.findState=undefined;
    return {activeMatchOrdinal:0,matches:0};
  }
  const matches=[];
  const walker=document.createTreeWalker(document.body,NodeFilter.SHOW_TEXT);
  const query=text.toLowerCase();
  for(let node=walker.nextNode();node;node=walker.nextNode()){
    const parent=node.parentElement;
    if (!parent || !parent.checkVisibility({visibilityProperty:true}) || parent.closest("script,style,template")) continue;
    const value=node.data.toLowerCase();
    for(let offset=value.indexOf(query);offset>=0;offset=value.indexOf(query,offset+query.length)){
      if (offset+query.length<=node.data.length) matches.push([node,offset]);
    }
  }
  if (!matches.length) return {activeMatchOrdinal:0,matches:0};
  const start = newSession || globalThis.findState?.text !== text;
  const index = start ? (forward?0:matches.length-1)
    : (globalThis.findState.index+(forward?1:-1)+matches.length)%matches.length;
  globalThis.findState={text,index};
  const [node,offset]=matches[index];
  const range=document.createRange();
  range.setStart(node,offset);
  range.setEnd(node,offset+query.length);
  selection.addRange(range);
  node.parentElement.scrollIntoView({block:"nearest"});
  return {activeMatchOrdinal:index+1,matches:matches.length};
}"#;
