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
    pub(super) fn launch(home: &Path) -> Result<(BrowserPipe, Self), String> {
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
        let pipe = BrowserPipe::launch(&profile.0, WIDTH, HEIGHT)?;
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

pub(super) struct Tab {
    tx: mpsc::Sender<Request>,
    stop: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
}

impl Tab {
    pub(super) fn alive(&self) -> bool {
        !self.thread.is_finished()
    }

    pub(super) fn new(home: &Path, settings: Settings) -> Result<Self, IpcError> {
        let (tx, rx) = mpsc::channel::<Request>();
        let stop = Arc::new(AtomicBool::new(false));
        let mut page = Page::launch(home, settings, stop.clone()).map_err(|_| {
            error(
                PREVIEW_CREATE_TAB_CHANNEL,
                "The isolated browser is unavailable",
            )
        })?;
        let thread = thread::Builder::new()
            .name("preview-tab".into())
            .spawn(move || {
                loop {
                    page.events(None);
                    let request = match page.event_interval() {
                        Some(interval) => match rx.recv_timeout(interval) {
                            Ok(r) => r,
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(_) => break,
                        },
                        None => match rx.recv() {
                            Ok(r) => r,
                            Err(_) => break,
                        },
                    };
                    if request.channel == PREVIEW_CLOSE_TAB_CHANNEL {
                        drop(page);
                        let _ = request.reply.send(Ok(Value::Null));
                        break;
                    }
                    let reply = page.invoke(&request.channel, request.options);
                    let disconnected = reply.is_err() && !page.connected();
                    if request.reply.send(reply).is_err() || disconnected {
                        break;
                    }
                }
            })
            .map_err(|_| error(PREVIEW_CREATE_TAB_CHANNEL, "Cannot start preview worker"))?;
        Ok(Self { tx, stop, thread })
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
            .send(Request {
                channel: channel.into(),
                options,
                reply,
            })
            .map_err(|_| failed())?;
        rx.recv_timeout(Duration::from_secs(45))
            .map_err(|_| failed())?
            .map_err(|_| error(channel, "Browser operation failed"))
    }
}
