//! One browser process and ephemeral profile per tab.
use super::controller::{Controller, Outcome};
use super::*;
use coop_preview_protocol::picker;
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;
use tokio::sync::{OwnedSemaphorePermit, oneshot};

type Request = (String, Value, oneshot::Sender<Outcome>);
type Picker = picker::Slot<oneshot::Sender<Outcome>>;

fn check_picker(slot: &mut Picker, page: &mut Controller, cancel: bool) {
    if let Some((reply, result)) = slot.check(
        |reply| cancel || reply.is_closed(),
        |method, params| page.call(method, params),
    ) {
        let _ = reply.send(result.and_then(|raw| {
            picker::submission(
                &raw,
                &crate::auth::random_hex(16),
                &crate::auth_schema::format_unix_secs_rfc3339(unix_now_secs()),
            )
        }));
    }
}

struct TabQueue {
    items: Mutex<VecDeque<Request>>,
    wake: Notify,
    stop_stream: AtomicBool,
}

impl TabQueue {
    fn new() -> Self {
        Self {
            items: Mutex::new(VecDeque::new()),
            wake: Notify::new(),
            stop_stream: AtomicBool::new(false),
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
    interactive: Mutex<Option<(String, std::sync::Weak<OwnedSemaphorePermit>)>>,
    stop: tokio_util::sync::CancellationToken,
    exited: tokio_util::sync::CancellationToken,
}

impl Drop for Tab {
    fn drop(&mut self) {
        // A disconnected caller can release the last tab without sending close.
        self.close();
    }
}

impl Tab {
    // Only the same authenticated session can share control between the
    // picker and its input stream. Agent operations retain exclusive access.
    pub(super) fn interactive_control(&self, session: &str) -> Option<Arc<OwnedSemaphorePermit>> {
        let mut current = self.interactive.lock();
        if let Some((owner, control)) = current.as_ref()
            && let Some(permit) = control.upgrade()
        {
            return (owner == session).then_some(permit);
        }
        let permit = Arc::new(self.controlled.clone().try_acquire_owned().ok()?);
        *current = Some((session.into(), Arc::downgrade(&permit)));
        Some(permit)
    }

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
            interactive: Mutex::default(),
            profile: profile.into(),
            viewer: Arc::new(tokio::sync::Semaphore::new(1)),
            controlled: Arc::new(tokio::sync::Semaphore::new(1)),
            events: broadcast::channel(16).0,
            stop: tokio_util::sync::CancellationToken::new(),
            exited: tokio_util::sync::CancellationToken::new(),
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
        let exited = tokio_util::sync::CancellationToken::new();
        let exit_guard = exited.clone().drop_guard();
        let sink = events.clone();
        let (ready, startup) = oneshot::channel();
        std::thread::Builder::new()
            .name("preview-tab".into())
            .spawn(move || {
                let _exit_guard = exit_guard;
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
                let mut picker = Picker::default();
                while !stopped.is_cancelled() {
                    // Consume cancellation before the next viewer's queued start.
                    if worker_queue.stop_stream.swap(false, Ordering::AcqRel) {
                        let _ = page.invoke("stopStream", json!({}));
                    }
                    page.pump();
                    check_picker(&mut picker, &mut page, false);
                    if stopped.is_cancelled() {
                        break;
                    }
                    let interval = page.interval();
                    let interval = picker.delay().map_or(interval, |d| d.min(interval));
                    let active_media = interval < Duration::from_millis(200);
                    let next_req = {
                        let mut guard = worker_queue.items.lock();
                        if worker_queue.stop_stream.load(Ordering::Acquire) {
                            continue;
                        }
                        guard.pop_front()
                    };
                    let Some((op, args, reply)) = next_req else {
                        let delay = if active_media {
                            settle_step = 0;
                            Some(interval)
                        } else {
                            IDLE_SETTLE_MS.get(settle_step).map(|ms| {
                                settle_step += 1;
                                Duration::from_millis(*ms)
                            })
                        };
                        runtime.block_on(async {
                            let wake = worker_queue.wake.notified();
                            tokio::select! {
                                biased;
                                _ = stopped.cancelled() => {}
                                _ = async {
                                    if let Some(delay) = delay {
                                        let _ = tokio::time::timeout(delay, wake).await;
                                    } else {
                                        wake.await;
                                    }
                                } => {}
                            }
                        });
                        continue;
                    };
                    settle_step = 0;
                    if reply.is_closed() || stopped.is_cancelled() {
                        continue;
                    }
                    if op == "pickElement" {
                        if let Err((reply, reason)) =
                            picker.start(reply, |method, params| page.call(method, params))
                        {
                            let _ = reply.send(Err(reason));
                        }
                        continue;
                    }
                    let result = if op == "cancelPickElement" {
                        check_picker(&mut picker, &mut page, true);
                        Ok(Value::Null)
                    } else {
                        page.invoke(&op, args)
                    };
                    let _ = reply.send(result);
                }
                let _ = sink.send(Arc::new(json!({"type":"gone"})));
            })
            .map_err(|_| "Cannot create preview worker")?;
        let startup_guard = stop.clone().drop_guard();
        tokio::time::timeout(Duration::from_secs(65), startup)
            .await
            .map_err(|_| "Browser startup timed out")?
            .map_err(|_| "Browser closed")??;
        startup_guard.disarm();
        Ok(Arc::new(Self {
            id: crate::auth::random_hex(16),
            thread: thread.into(),
            owner: owner.into(),
            queue: Some(queue),
            desktop: None,
            interactive: Mutex::default(),
            profile: "incognito".into(),
            events,
            viewer: Arc::new(tokio::sync::Semaphore::new(1)),
            controlled: Arc::new(tokio::sync::Semaphore::new(1)),
            stop,
            exited,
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
            // Reserve one slot for cancellation even during input bursts.
            let capacity = if op == "cancelPickElement" { 9 } else { 8 };
            if self.stop.is_cancelled() || items.len() >= capacity {
                return Err("Browser busy or closed");
            }
            items.push_back((op.into(), args, tx));
        }
        queue.wake.notify_one();
        let timeout = if op == "pickElement" {
            picker::TIMEOUT + Duration::from_secs(5)
        } else {
            Duration::from_secs(65)
        };
        tokio::time::timeout(timeout, rx)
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
    pub(super) fn stop_stream(&self) {
        if let Some(queue) = &self.queue {
            queue.stop_stream.store(true, Ordering::Release);
            queue.wake.notify_one();
        }
    }

    pub(crate) async fn close_and_wait(&self) {
        self.close();
        if self.queue.is_some() {
            self.exited.cancelled().await;
        }
    }

    pub fn close(&self) {
        self.stop.cancel();
        if let Some(queue) = &self.queue {
            queue.wake.notify_one();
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
        let mut guards = Vec::new();
        for tab in tabs.iter() {
            if matches(tab) {
                guards.push(
                    tab.controlled
                        .clone()
                        .try_acquire_owned()
                        .map_err(|_| "Preview tab is busy")?,
                );
            }
        }
        if id.is_some() && guards.is_empty() {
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

#[cfg(test)]
#[test]
fn last_tab_owner_cancels_and_wakes_the_worker() -> Result<(), &'static str> {
    use futures_util::FutureExt;

    let queue = Arc::new(TabQueue::new());
    let mut tab = Tab::local("thread", "owner", "profile");
    Arc::get_mut(&mut tab).ok_or("tab already shared")?.queue = Some(queue.clone());
    let stop = tab.stop.clone();
    let second = tab.clone();
    drop(tab);
    assert!(!stop.is_cancelled());
    drop(second);
    assert!(stop.is_cancelled());
    assert!(queue.wake.notified().now_or_never().is_some());
    Ok(())
}

#[cfg(test)]
#[tokio::test]
async fn stop_stream_wakes_even_when_queue_is_full() {
    let queue = Arc::new(TabQueue::new());
    for _ in 0..8 {
        queue
            .items
            .lock()
            .push_back(("status".into(), json!({}), oneshot::channel().0));
    }
    let mut tab = Tab::local("thread", "owner", "profile");
    if let Some(tab) = Arc::get_mut(&mut tab) {
        tab.queue = Some(queue.clone());
    }
    assert!(tab.request("stopStream", json!({})).await.is_err());
    tab.stop_stream();
    queue.wake.notified().await;
    assert!(queue.stop_stream.swap(false, Ordering::AcqRel));
    assert_eq!(queue.items.lock().len(), 8);
}
