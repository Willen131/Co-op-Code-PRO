use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};

#[derive(Default)]
pub(super) struct Stream {
    pending: Option<u64>,
    next: Option<Value>,
    fallback: Option<Value>,
    captured: Option<Instant>,
}

impl Stream {
    // The viewer ACK has no id. Keep the displayed frame's id until it arrives.
    fn queue(&mut self, mut frame: Value) -> (Option<Value>, Option<u64>) {
        let Some(id) = frame["sessionId"].as_u64() else {
            return (None, None);
        };
        if self.pending.is_some() {
            let skipped = self
                .next
                .replace(frame)
                .and_then(|old| old["sessionId"].as_u64());
            return (None, skipped);
        }
        self.pending = Some(id);
        let mut event = json!({"type":"jpeg"});
        event["data"] = frame["data"].take();
        (Some(event), None)
    }
    fn acknowledge(&mut self) -> Option<(u64, Option<Value>)> {
        Some((self.pending.take()?, self.next.take()))
    }
}

#[test]
fn slow_viewer_acknowledges_the_displayed_frame_then_gets_the_latest() {
    let mut stream = Stream::default();
    let frame = |id: u64| json!({"sessionId":id,"data":id.to_string()});
    assert_eq!(
        stream.queue(frame(1)),
        (Some(json!({"type":"jpeg","data":"1"})), None)
    );
    assert_eq!(stream.queue(frame(2)), (None, None));
    assert_eq!(stream.queue(frame(3)), (None, Some(2)));
    assert_eq!(stream.acknowledge(), Some((1, Some(frame(3)))));
    assert_eq!(stream.acknowledge(), None);
}

fn bounded(queue: &mut VecDeque<Value>, entry: Value) {
    if queue.len() == 50 {
        queue.pop_front();
    }
    queue.push_back(entry);
}
fn short(v: &Value, max: usize) -> String {
    v.as_str().unwrap_or_default().chars().take(max).collect()
}

impl Controller {
    pub(super) fn start_stream(&mut self, mut options: Value) -> Outcome {
        let status = self.status()?;
        options["format"] = json!("jpeg");
        let fallback = if matches!(self.engine, Engine::Cef(_))
            || self.call("Page.startScreencast", options.clone()).is_err()
        {
            Some(options)
        } else {
            None
        };
        self.stream = Some(Stream {
            fallback,
            ..Default::default()
        });
        Ok(status)
    }
    pub(super) fn stop_stream(&mut self) -> Outcome {
        if self.stream.take().is_some_and(|s| s.fallback.is_none()) {
            self.call("Page.stopScreencast", json!({}))?;
        }
        Ok(json!({}))
    }
    fn frame(&mut self, params: Value) {
        let Some(stream) = self.stream.as_mut() else {
            return;
        };
        let (event, skipped) = stream.queue(params);
        if let Some(event) = event {
            self.send(event)
        }
        if let Some(id) = skipped {
            let _ = self.call("Page.screencastFrameAck", json!({"sessionId":id}));
        }
    }
    pub(super) fn ack(&mut self) -> Outcome {
        let Some(stream) = self.stream.as_mut() else {
            return Ok(json!({}));
        };
        let Some((id, next)) = stream.acknowledge() else {
            return Ok(json!({}));
        };
        if stream.fallback.is_none() {
            self.call("Page.screencastFrameAck", json!({"sessionId":id}))?;
        }
        if let Some(frame) = next {
            self.frame(frame);
        }
        Ok(json!({}))
    }
    fn fallback_frame(&mut self) {
        let Some(stream) = self.stream.as_mut() else {
            return;
        };
        let Some(opts) = stream.fallback.as_ref() else {
            return;
        };
        if stream.pending.is_some()
            || !self.dialog.is_null()
            || stream
                .captured
                .is_some_and(|t| t.elapsed() < Duration::from_millis(100))
        {
            return;
        }
        stream.captured = Some(Instant::now());
        let quality = opts["quality"].as_u64().unwrap_or(70);
        let w = self.viewport["width"].as_f64().unwrap_or(1280.);
        let h = self.viewport["height"].as_f64().unwrap_or(800.);
        let scale = (opts["maxWidth"].as_f64().unwrap_or(w) / w)
            .min(opts["maxHeight"].as_f64().unwrap_or(h) / h)
            .min(1.);
        let params = json!({"format":"jpeg","quality":quality,"captureBeyondViewport":false,
            "clip":{"x":0,"y":0,"width":w,"height":h,"scale":scale}});
        if let Ok(mut data) = self.call("Page.captureScreenshot", params) {
            data["sessionId"] = json!(0);
            self.frame(data);
        }
    }
    pub(super) fn drain(&mut self) {
        let events = match &mut self.engine {
            Engine::Chromium(pipe) => pipe.drain_events(),
            Engine::Cef(cef) => cef.drain(&self.stop),
        };
        for mut event in events {
            let mut params = event["params"].take();
            let p = &mut params;
            let method = event["method"].as_str().unwrap_or_default();
            match method {
                "Page.screencastFrame" if self.stream.is_some() => self.frame(p.take()),
                "Page.javascriptDialogOpening" => self.set_dialog(json!({
                    "type":p["type"],
                    "message":short(&p["message"],16384),
                    "defaultValue":short(&p["defaultPrompt"],16384)
                })),
                "Page.javascriptDialogClosed" => self.set_dialog(Value::Null),
                "Page.fileChooserOpened" => self.open_chooser(p),
                "Page.frameNavigated" => {
                    if p["frame"]["parentId"].is_null() {
                        self.close_chooser();
                    }
                    if let Some(url) = p["frame"]["url"]
                        .as_str()
                        .and_then(|s| reqwest::Url::parse(s).ok())
                        && matches!(url.scheme(), "http" | "https")
                    {
                        self.origins.insert(url.origin().ascii_serialization());
                    }
                }
                "Browser.downloadWillBegin" | "Browser.downloadProgress" => {
                    self.download(method, p)
                }
                "Runtime.consoleAPICalled" => {
                    let text = p["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(32)
                        .map(|arg| {
                            if arg["value"].is_string() {
                                short(&arg["value"], 1000)
                            } else if arg["description"].is_string() {
                                short(&arg["description"], 1000)
                            } else {
                                arg["value"].to_string()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    let text = text.chars().take(1000).collect::<String>();
                    bounded(
                        &mut self.logs,
                        json!({"level":p["type"],"text":text,"timestamp":now()}),
                    );
                }
                "Runtime.exceptionThrown" => {
                    let d = &p["exceptionDetails"];
                    let text = d["exception"].get("description").unwrap_or(&d["text"]);
                    bounded(
                        &mut self.logs,
                        json!({"level":"error","text":short(text,1000),"timestamp":now()}),
                    );
                }
                "Network.requestWillBeSent" => {
                    if self.requests.len() >= 512 {
                        self.requests.clear()
                    }
                    self.requests.insert(
                        short(&p["requestId"], 128),
                        short(&p["request"]["method"], 32),
                    );
                }
                "Network.responseReceived" => {
                    let verb = self
                        .requests
                        .remove(p["requestId"].as_str().unwrap_or_default())
                        .unwrap_or_default();
                    bounded(
                        &mut self.network,
                        json!({
                            "url":short(&p["response"]["url"],2048),
                            "method":verb,"status":p["response"]["status"],"failed":false,"timestamp":now()
                        }),
                    );
                }
                "Network.loadingFailed" => {
                    self.requests
                        .remove(p["requestId"].as_str().unwrap_or_default());
                }
                "Inspector.detached" | "Inspector.targetCrashed" | "Target.detachedFromTarget" => {
                    self.stop.cancel()
                }
                _ => {}
            }
        }
        self.fallback_frame();
    }
    pub(super) fn set_dialog(&mut self, dialog: Value) {
        if dialog != self.dialog {
            self.dialog = dialog;
            self.send(json!({"type":"dialog","dialog":self.dialog}));
        }
    }
    fn open_chooser(&mut self, p: &Value) {
        let Some(node) = p["backendNodeId"].as_u64() else {
            return;
        };
        self.close_chooser();
        let desc = self
            .call("DOM.describeNode", json!({"backendNodeId":node}))
            .unwrap_or_default();
        let accept = desc["node"]["attributes"]
            .as_array()
            .and_then(|list| list.as_chunks::<2>().0.iter().find(|a| a[0] == "accept"))
            .map(|a| short(&a[1], 2048))
            .unwrap_or_default();
        self.chooser = json!({"type":"fileChooser","id":crate::auth::random_hex(16),"multiple":p["mode"]=="selectMultiple","accept":accept});
        self.send(self.chooser.clone());
        self.chooser["node"] = json!(node);
    }
    fn close_chooser(&mut self) {
        if !self.chooser.is_null() {
            self.send(json!({"type":"fileChooserClosed","id":self.chooser["id"]}));
            self.chooser = Value::Null;
        }
    }
    pub(super) fn upload(&mut self, a: &Value) -> Outcome {
        if self.chooser.is_null() || self.chooser["id"] != a["id"] {
            return Ok(json!(false));
        }
        let files = a["files"].as_array().ok_or("Missing files")?;
        if files.len() > 1 && self.chooser["multiple"] != true {
            return Ok(json!(false));
        }
        let mut paths = Vec::new();
        for file in files {
            let name = file["name"]
                .as_str()
                .filter(|v| valid_name(v))
                .ok_or("Invalid upload name")?;
            let bytes = STANDARD
                .decode(file["buffer"].as_str().ok_or("Missing upload")?)
                .map_err(|_| "Invalid upload")?;
            let dir = self.profile.0.join(crate::auth::random_hex(16));
            fs::create_dir(&dir).map_err(|_| "Cannot stage upload")?;
            let path = dir.join(name);
            fs::write(&path, bytes).map_err(|_| "Cannot stage upload")?;
            paths.push(path);
        }
        if !paths.is_empty() {
            self.call(
                "DOM.setFileInputFiles",
                json!({"backendNodeId":self.chooser["node"],"files":paths}),
            )?;
        }
        self.close_chooser();
        Ok(json!(true))
    }
    fn download(&mut self, method: &str, p: &Value) {
        let Some(id) = p["guid"].as_str().filter(|s| {
            !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        }) else {
            return;
        };
        if method == "Browser.downloadWillBegin" {
            self.downloads.insert(
                id.into(),
                json!({"fileName":short(&p["suggestedFilename"],255)}),
            );
        } else if p["state"] == "canceled" {
            self.downloads.remove(id);
        } else if p["state"] == "completed" {
            let path = self.profile.downloads().join(id);
            let Some(info) = self.downloads.get_mut(id) else {
                return;
            };
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return;
            };
            if !meta.is_file() {
                return;
            }
            info["path"] = json!(path);
            let event = json!({"type":"download","id":id,"fileName":info["fileName"],"sizeBytes":meta.len()});
            self.send(event);
        }
    }
}

fn valid_name(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return false;
    }
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !((base.starts_with("COM") || base.starts_with("LPT")) && base.chars().count() == 4)
}

#[test]
fn upload_names_cannot_escape_the_private_directory() {
    for name in [
        "",
        ".",
        "..",
        "a/../x",
        "C:\\secret",
        "x:stream",
        "NUL.txt",
        "com1.dat",
        "aux .txt",
        "file.",
    ] {
        assert!(!valid_name(name))
    }
    assert!(valid_name("report 1.txt"));
}
