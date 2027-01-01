use super::*;
use super::{page::Page, settings::Settings};
use coop_process_guard::BrowserPipe;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

pub(super) struct Profile(PathBuf);

impl Profile {
    pub(super) fn launch(
        home: &Path,
        initialize: impl FnMut(&mut BrowserPipe) -> Result<(), String>,
    ) -> Result<(BrowserPipe, Self), String> {
        let path = home.join(format!("preview-{:032x}", rand::random::<u128>()));
        if !home.is_absolute() {
            return Err("Invalid preview home".into());
        }
        let dir = std::fs::DirBuilder::new();
        #[cfg(unix)]
        let dir = {
            let mut private = dir;
            std::os::unix::fs::DirBuilderExt::mode(&mut private, 0o700);
            private
        };
        dir.create(&path).map_err(|e| e.to_string())?;
        let profile = Self(path);
        let pipe = BrowserPipe::launch_with(&profile.0, WIDTH, HEIGHT, initialize)?;
        Ok((pipe, profile))
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Request {
    channel: String,
    options: Value,
    reply: mpsc::Sender<Result<Value, String>>,
}

fn check_picker(
    picker: &mut picker::Slot<Value>,
    page: &mut Page,
    output: &Option<PickerOutput>,
    cancel: bool,
) {
    if let Some((mut request, result)) = picker.check(|_| cancel, |m, p| page.picker_call(m, p))
        && let Some(emit) = output
    {
        match result.and_then(|raw| pick_result(&raw)) {
            Ok(value) => request["value"] = value,
            Err(_) => request["error"] = json!("Preview operation failed"),
        }
        emit(request);
    }
}

pub(super) struct Tab {
    tx: Option<mpsc::Sender<Request>>,
    stop: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        // Disconnect before waking. Otherwise the worker could park again before
        // Rust drops the sender, leaving the Chromium process and profile alive.
        self.stop.store(true, Ordering::Release);
        drop(self.tx.take());
        self.thread.thread().unpark();
    }
}

impl Tab {
    pub(super) fn alive(&self) -> bool {
        !self.thread.is_finished()
    }

    pub(super) fn new(
        home: &Path,
        settings: Settings,
        output: Option<PickerOutput>,
    ) -> Result<Self, IpcError> {
        let (tx, rx) = mpsc::channel::<Request>();
        let stop = Arc::new(AtomicBool::new(false));
        let mut page = Page::launch(home, settings, stop.clone()).map_err(|reason| {
            tracing::warn!(%reason, "Isolated preview launch failed");
            #[cfg(test)]
            eprintln!("Isolated preview launch failed: {reason}");
            error(
                PREVIEW_CREATE_TAB_CHANNEL,
                "The isolated browser is unavailable",
            )
        })?;
        let thread = thread::Builder::new()
            .name("preview-tab".into())
            .spawn(move || {
                let mut picker = picker::Slot::default();
                page.wake_on_events();
                loop {
                    page.events(None);
                    if page.disconnected() {
                        check_picker(&mut picker, &mut page, &output, true);
                        break;
                    }
                    check_picker(&mut picker, &mut page, &output, false);
                    let request = match rx.try_recv() {
                        Ok(request) => request,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            check_picker(&mut picker, &mut page, &output, true);
                            break;
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            page.wait_for_events(picker.delay());
                            continue;
                        }
                    };
                    if request.channel == PREVIEW_PICK_ELEMENT_CHANNEL {
                        let pending = json!({"surfacePending":request.options["token"]});
                        let result = if output.is_none() {
                            Err("Picker disconnected".into())
                        } else {
                            picker
                                .start(request.options, |m, p| page.picker_call(m, p))
                                .map(|()| pending)
                                .map_err(|(_, msg)| msg.to_owned())
                        };
                        let _ = request.reply.send(result);
                        continue;
                    }
                    if matches!(
                        request.channel.as_str(),
                        PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL | PREVIEW_CLOSE_TAB_CHANNEL
                    ) {
                        check_picker(&mut picker, &mut page, &output, true);
                    }
                    if request.channel == PREVIEW_CANCEL_PICK_ELEMENT_CHANNEL {
                        let _ = request.reply.send(Ok(Value::Null));
                        continue;
                    }
                    if request.channel == PREVIEW_CLOSE_TAB_CHANNEL {
                        drop(page);
                        let _ = request.reply.send(Ok(Value::Null));
                        break;
                    }
                    let reply = page.invoke(&request.channel, request.options);
                    if reply.is_err()
                        && (request.channel == PREVIEW_CREATE_TAB_CHANNEL || !page.connected())
                    {
                        check_picker(&mut picker, &mut page, &output, true);
                        drop(page);
                        let _ = request.reply.send(reply);
                        break;
                    }
                    if request.reply.send(reply).is_err() {
                        check_picker(&mut picker, &mut page, &output, true);
                        break;
                    }
                }
            })
            .map_err(|_| error(PREVIEW_CREATE_TAB_CHANNEL, "Cannot start preview worker"))?;
        Ok(Self {
            tx: Some(tx),
            stop,
            thread,
        })
    }

    pub(super) fn request(&self, channel: &str, options: Value) -> Reply {
        if matches!(
            channel,
            PREVIEW_STOP_LOADING_CHANNEL | PREVIEW_CLOSE_TAB_CHANNEL
        ) {
            self.stop.store(true, Ordering::Release);
        }
        let (reply, rx) = mpsc::channel();
        let failed = || error(channel, "Isolated browser stopped responding");
        self.tx
            .as_ref()
            .ok_or_else(failed)?
            .send(Request {
                channel: channel.into(),
                options,
                reply,
            })
            .map_err(|_| failed())?;
        self.thread.thread().unpark();
        rx.recv_timeout(Duration::from_secs(45))
            .map_err(|_| failed())?
            .map_err(|_| error(channel, "Browser operation failed"))
    }
}

#[test]
fn dropping_tab_disconnects_and_wakes_idle_worker() -> Result<(), Box<dyn std::error::Error>> {
    let (tx, rx) = mpsc::channel::<Request>();
    let (ready, started) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let thread = thread::spawn(move || {
        let _ = ready.send(());
        loop {
            thread::park();
            if matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                let _ = done.send(());
                break;
            }
        }
    });
    started.recv_timeout(Duration::from_secs(5))?;
    drop(Tab {
        tx: Some(tx),
        stop: Arc::clone(&stop),
        thread,
    });
    finished.recv_timeout(Duration::from_secs(5))?;
    assert!(stop.load(Ordering::Acquire));
    Ok(())
}
