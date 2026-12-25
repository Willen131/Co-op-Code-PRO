//! One browser process and ephemeral profile per tab.
use super::controller::{Controller, Outcome};
use super::*;
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use tokio::sync::oneshot;

type Request = (String, Value, oneshot::Sender<Outcome>);
struct TabQueue {
    items: Mutex<VecDeque<Request>>,
    wake: Condvar,
}

impl TabQueue {
    fn new() -> Self {
        Self {
            items: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
        }
    }
}

pub(crate) struct Tab {
    pub id: String,
    pub thread: String,
    pub owner: String,
    queue: Option<Arc<TabQueue>>,
    pub(super) desktop: Option<Mutex<Value>>,
    pub(super) profile: String,
    pub events: broadcast::Sender<Arc<Value>>,
    pub viewer: Arc<tokio::sync::Semaphore>,
    pub controlled: Arc<tokio::sync::Semaphore>,
    stop: tokio_util::sync::CancellationToken,
}

impl Tab {
    pub(super) fn local(thread: &str, owner: &str, profile: &str) -> Arc<Self> {
        let id = crate::auth::random_hex(16);
        let snapshot = json!({"threadId":thread,"tabId":id,"runtime":"desktop","profileId":profile,
            "navStatus":{"_tag":"Idle"},"canGoBack":false,"canGoForward":false,"viewport":{"_tag":"fill"}});
        Arc::new(Self {
            id,
            thread: thread.into(),
            owner: owner.into(),
            queue: None,
            desktop: Some(Mutex::new(snapshot)),
            profile: profile.into(),
            viewer: Arc::new(tokio::sync::Semaphore::new(1)),
            controlled: Arc::new(tokio::sync::Semaphore::new(1)),
            events: broadcast::channel(16).0,
            stop: tokio_util::sync::CancellationToken::new(),
        })
    }
    fn active(&self) -> bool {
        !self.stop.is_cancelled()
    }
    pub async fn open(
        thread: &str,
        owner: &str,
        extensions: std::path::PathBuf,
    ) -> Result<Arc<Self>, &'static str> {
        let queue = Arc::new(TabQueue::new());
        let worker_queue = Arc::clone(&queue);
        let (events, _) = broadcast::channel(16);
        let stop = tokio_util::sync::CancellationToken::new();
        let runtime = tokio::runtime::Handle::current();
        let stopped = stop.clone();
        let sink = events.clone();
        let (ready, startup) = oneshot::channel();
        std::thread::Builder::new()
            .name("preview-tab".into())
            .spawn(move || {
                let _entered = runtime.enter();
                let _on_exit = stopped.clone().drop_guard();
                let mut page = match Controller::launch(sink.clone(), stopped.clone(), &extensions)
                {
                    Ok(page) => page,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                if ready.send(Ok(())).is_err() {
                    return;
                }
                const IDLE_SETTLE_MS: [u64; 3] = [250, 500, 1_000];
                let mut settle_step: usize = 0;
                while !stopped.is_cancelled() {
                    page.pump();
                    if stopped.is_cancelled() {
                        break;
                    }
                    let interval = page.interval();
                    let active_media = interval < Duration::from_millis(200);
                    let next_req = {
                        let mut guard = worker_queue.items.lock();
                        if guard.is_empty() && !stopped.is_cancelled() {
                            if active_media {
                                settle_step = 0;
                                worker_queue.wake.wait_for(&mut guard, interval);
                            } else if let Some(&delay_ms) = IDLE_SETTLE_MS.get(settle_step) {
                                settle_step += 1;
                                worker_queue
                                    .wake
                                    .wait_for(&mut guard, Duration::from_millis(delay_ms));
                            } else {
                                worker_queue.wake.wait(&mut guard);
                            }
                        }
                        guard.pop_front()
                    };
                    let Some((op, args, reply)) = next_req else {
                        continue;
                    };
                    settle_step = 0;
                    if reply.is_closed() || stopped.is_cancelled() {
                        continue;
                    }
                    let result = page.invoke(&op, args);
                    let _ = reply.send(result);
                }
                let _ = sink.send(Arc::new(json!({"type":"gone"})));
            })
            .map_err(|_| "Cannot create preview worker")?;
        tokio::time::timeout(Duration::from_secs(65), startup)
            .await
            .map_err(|_| "Browser startup timed out")?
            .map_err(|_| "Browser closed")??;
        Ok(Arc::new(Self {
            id: crate::auth::random_hex(16),
            thread: thread.into(),
            owner: owner.into(),
            queue: Some(queue),
            desktop: None,
            profile: "incognito".into(),
            events,
            viewer: Arc::new(tokio::sync::Semaphore::new(1)),
            controlled: Arc::new(tokio::sync::Semaphore::new(1)),
            stop,
        }))
    }
    pub async fn request(&self, op: &str, args: Value) -> Result<Value, &'static str> {
        let queue = self
            .queue
            .as_ref()
            .ok_or("This tab is controlled by its desktop client")?;
        let (tx, rx) = oneshot::channel();
        {
            let mut items = queue.items.lock();
            if self.stop.is_cancelled() || items.len() >= 8 {
                return Err("Browser busy or closed");
            }
            items.push_back((op.into(), args, tx));
        }
        queue.wake.notify_one();
        tokio::time::timeout(Duration::from_secs(65), rx)
            .await
            .map_err(|_| "Browser operation timed out")?
            .map_err(|_| "Browser closed")?
    }
    pub async fn snapshot(&self) -> Result<Value, &'static str> {
        if let Some(snapshot) = &self.desktop {
            return Ok(snapshot.lock().clone());
        }
        let state = self.request("status", json!({})).await?;
        Ok(
            json!({"threadId":self.thread,"tabId":self.id,"runtime":"server","headless":true,"profileId":self.profile,
            "navStatus":{"_tag":"Success","url":state["url"],"title":state["title"]},
            "canGoBack":state["canGoBack"],"canGoForward":state["canGoForward"],
            "viewport":state["viewportSetting"],"zoomFactor":state["zoomFactor"],"colorScheme":state["colorScheme"],
            "updatedAt":crate::auth_schema::format_unix_secs_rfc3339(unix_now_secs())}),
        )
    }
    pub fn close(&self) {
        self.stop.cancel();
        if let Some(queue) = &self.queue {
            queue.wake.notify_all();
        }
    }
}

#[derive(Default)]
pub(crate) struct Tabs {
    pub(crate) extensions: std::path::PathBuf,
    inner: Mutex<Vec<Arc<Tab>>>,
    pub(super) profiles: Mutex<Value>,
    epoch: std::sync::OnceLock<String>,
    events: std::sync::OnceLock<broadcast::Sender<Value>>,
    revision: std::sync::atomic::AtomicU64,
}

impl Tabs {
    pub(crate) fn new(home: &std::path::Path) -> Self {
        Self {
            extensions: home.join("extensions"),
            ..Self::default()
        }
    }

    pub(super) fn server_profile(&self, id: &str) -> Vec<Arc<Tab>> {
        self.inner
            .lock()
            .iter()
            .filter(|t| t.active() && t.desktop.is_none() && t.profile == id)
            .cloned()
            .collect()
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.events
            .get_or_init(|| broadcast::channel(64).0)
            .subscribe()
    }
    pub fn emit(&self, tab: &Tab, kind: &str, snapshot: Option<&Value>) {
        self.emit_request(tab, kind, snapshot, Value::Null)
    }
    pub(super) fn emit_request(
        &self,
        tab: &Tab,
        kind: &str,
        snapshot: Option<&Value>,
        request: Value,
    ) {
        let revision = self
            .revision
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if let Some(events) = self.events.get() {
            let mut event = json!({"threadId":tab.thread,"tabId":tab.id,"type":kind,
                "serverEpoch":self.epoch.get_or_init(||crate::auth::random_hex(12)),
                "revision":revision,"createdAt":crate::auth_schema::format_unix_secs_rfc3339(unix_now_secs())});
            if kind == "failed"
                && let Some(value) = snapshot
            {
                for field in ["url", "title", "code", "description", "download"] {
                    if let Some(v) = value["navStatus"].get(field) {
                        event[field] = v.clone();
                    }
                }
            } else if let Some(value) = snapshot {
                event["snapshot"] = value.clone();
            }
            if request.as_object().is_some_and(|r| !r.is_empty()) {
                event["request"] = request;
            }
            let _ = events.send(event);
        }
    }
    pub fn list(&self, thread: &str) -> Vec<Arc<Tab>> {
        let mut tabs = self.inner.lock();
        tabs.retain(|t| t.active());
        tabs.iter()
            .filter(|t| t.thread == thread)
            .cloned()
            .collect()
    }
    pub fn find(&self, thread: &str, id: &str) -> Option<Arc<Tab>> {
        self.list(thread).into_iter().find(|t| t.id == id)
    }
    pub fn add(&self, tab: Arc<Tab>) -> Result<(), &'static str> {
        let mut tabs = self.inner.lock();
        tabs.retain(|t| t.active());
        if tabs.len() >= 8 {
            return Err("The browser tab limit was reached");
        }
        tabs.push(tab);
        Ok(())
    }
    pub fn close_tabs(&self, thread: &str, id: Option<&str>) -> Result<(), &'static str> {
        let mut tabs = self.inner.lock();
        let matches = |t: &Tab| t.thread == thread && id.is_none_or(|id| id == t.id);
        let _guards = tabs
            .iter()
            .filter(|t| matches(t))
            .map(|t| t.controlled.clone().try_acquire_owned())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "Preview tab is busy")?;
        if id.is_some() && _guards.is_empty() {
            return Err("Tab closed");
        }
        tabs.retain(|t| {
            if matches(t) {
                t.controlled.close();
                self.emit(t, "closed", None);
                t.close();
                false
            } else {
                true
            }
        });
        Ok(())
    }
    pub async fn snapshot(
        &self,
        thread: &str,
        start: usize,
        limit: usize,
    ) -> Result<Value, &'static str> {
        let revision = self.revision.load(std::sync::atomic::Ordering::SeqCst);
        let all = self.list(thread);
        let mut sessions = vec![];
        for tab in all.iter().skip(start).take(limit) {
            sessions.push(tab.snapshot().await?);
        }
        let end = start.saturating_add(limit);
        Ok(
            json!({"sessions":sessions,"nextCursor":(end<all.len()).then_some(end),
            "serverEpoch":self.epoch.get_or_init(||crate::auth::random_hex(12)),
            "revision":revision}),
        )
    }
}
