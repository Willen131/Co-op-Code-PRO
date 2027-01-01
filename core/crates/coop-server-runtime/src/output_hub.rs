//! Non-persisted live command stdout/stderr delta hub with 100ms batch and 500ms max-flush/replace coalescing
//! Mirrors committed snapshots; 64 live + 16 finished LRU; 16 KiB overflow switches to Replace frame

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use coop_primitives::BoundedLru;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

#[path = "event_sink_output.rs"]
mod committed;

pub const COMMAND_OUTPUT_FRAME_INTERVAL_MS: u64 = 100;
pub const COMMAND_OUTPUT_REPLACE_INTERVAL_MS: u64 = 500;
pub const COMMAND_OUTPUT_OVERFLOW_BYTES: usize = 16 * 1024;
pub const TERMINAL_OUTPUT_TAIL_BYTES: usize = 64 * 1024;
pub const MAX_LIVE_COMMANDS: usize = 64;
pub const MAX_FINISHED_COMMANDS: usize = 16;

const ACTIVE_CHUNK_BYTES: usize = 4 * 1024;
const SUBSCRIBER_QUEUE_CAPACITY: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandOutputKey {
    pub thread_id: String,
    pub item_id: String,
}

impl CommandOutputKey {
    pub fn new(thread_id: impl Into<String>, item_id: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.into(),
            item_id: item_id.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandOutputFrameKind {
    Replace,
    Append,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandOutputFrame {
    pub kind: CommandOutputFrameKind,
    pub text: String,
    pub truncated: bool,
    pub running: bool,
}

#[derive(Debug, Clone)]
struct Frame {
    kind: CommandOutputFrameKind,
    text: Arc<str>,
    truncated: bool,
    running: bool,
}

impl Frame {
    fn into_public(self) -> CommandOutputFrame {
        CommandOutputFrame {
            kind: self.kind,
            text: self.text.to_string(),
            truncated: self.truncated,
            running: self.running,
        }
    }
}

mod activity;
use activity::ActivityLog;
pub use activity::{CommandActivity, CommandWait, MAX_ACTIVE_COMMANDS};
mod tail;
use tail::TailBuffer;

enum PushRes {
    Pushed,
    Full,
    Disconnected,
}

#[derive(Default)]
struct QueueState {
    frames: VecDeque<Frame>,
    producer_closed: bool,
    consumer_dropped: bool,
}

#[derive(Default)]
struct SubscriberQueue {
    state: Mutex<QueueState>,
    notify: Notify,
}

impl SubscriberQueue {
    fn is_disconnected(&self) -> bool {
        self.state.lock().consumer_dropped
    }

    fn try_push_append(&self, build: impl FnOnce() -> Frame) -> PushRes {
        let mut st = self.state.lock();
        if st.consumer_dropped {
            return PushRes::Disconnected;
        }
        if st.frames.len() >= SUBSCRIBER_QUEUE_CAPACITY {
            return PushRes::Full;
        }
        st.frames.push_back(build());
        drop(st);
        self.notify.notify_one();
        PushRes::Pushed
    }

    fn push_replace(&self, frame: Frame, close: bool) -> PushRes {
        let mut st = self.state.lock();
        let res = if st.consumer_dropped {
            PushRes::Disconnected
        } else {
            st.frames.clear();
            st.frames.push_back(frame);
            st.frames.shrink_to_fit();
            PushRes::Pushed
        };
        if close {
            st.producer_closed = true;
        }
        drop(st);
        self.notify.notify_one();
        res
    }

    fn push_terminal(
        &self,
        force_replace: bool,
        append: impl FnOnce() -> Frame,
        replace: impl FnOnce() -> Frame,
    ) {
        let mut st = self.state.lock();
        if !st.consumer_dropped {
            let use_replace = force_replace || st.frames.len() >= SUBSCRIBER_QUEUE_CAPACITY;
            let frame = if use_replace {
                st.frames.clear();
                st.frames.shrink_to_fit();
                replace()
            } else {
                append()
            };
            st.frames.push_back(frame);
        }
        st.producer_closed = true;
        drop(st);
        self.notify.notify_one();
    }

    fn pop(&self) -> Option<Frame> {
        let mut st = self.state.lock();
        let frame = st.frames.pop_front();
        if st.producer_closed && st.frames.is_empty() {
            st.frames.shrink_to_fit();
        }
        frame
    }

    fn disconnect_and_clear(&self) {
        let mut st = self.state.lock();
        st.consumer_dropped = true;
        st.frames.clear();
        st.frames.shrink_to_fit();
    }
}

struct SubscriberSlot {
    id: u64,
    queue: Arc<SubscriberQueue>,
    pending_append: Vec<Arc<str>>,
    pending_bytes: usize,
    needs_replace: bool,
    first_pending_at: Option<Instant>,
    last_sent_at: Option<Instant>,
}

impl SubscriberSlot {
    fn clear_pending(&mut self) {
        self.pending_append.clear();
        self.pending_append.shrink_to_fit();
        self.pending_bytes = 0;
    }
}

struct HubState {
    next_sub_id: u64,
    activity: ActivityLog,
    live_lru: BoundedLru<CommandOutputKey, ()>,
    live: HashMap<CommandOutputKey, TailBuffer>,
    finished_lru: BoundedLru<CommandOutputKey, ()>,
    finished: HashMap<CommandOutputKey, TailBuffer>,
    subscribers: HashMap<CommandOutputKey, Vec<SubscriberSlot>>,
}

/// Receiver handle for coalesced command output frames; unsubscribes on drop.
pub struct CommandOutputSubscription {
    key: CommandOutputKey,
    sub_id: u64,
    queue: Arc<SubscriberQueue>,
    hub: CommandOutputHub,
}

impl CommandOutputSubscription {
    pub async fn recv(&mut self) -> Option<CommandOutputFrame> {
        loop {
            let notified = self.queue.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let deadline = self.flush_pending();
            {
                let mut state = self.queue.state.lock();
                if let Some(frame) = state.frames.pop_front() {
                    return Some(frame.into_public());
                }
                if state.producer_closed {
                    return None;
                }
            }
            if let Some(at) = deadline {
                tokio::select! {
                    _ = notified => {},
                    _ = tokio::time::sleep_until(at.into()) => {},
                }
            } else {
                notified.await;
            }
        }
    }

    pub fn try_recv(&mut self) -> Option<CommandOutputFrame> {
        self.queue.pop().map(Frame::into_public)
    }
}

impl Drop for CommandOutputSubscription {
    fn drop(&mut self) {
        self.queue.disconnect_and_clear();
        let mut guard = self.hub.state.lock();
        if let Some(subs) = guard.subscribers.get_mut(&self.key) {
            subs.retain(|slot| slot.id != self.sub_id);
            if subs.is_empty() {
                guard.subscribers.remove(&self.key);
            } else {
                subs.shrink_to_fit();
            }
        }
    }
}

#[derive(Clone)]
pub struct CommandOutputHub {
    state: Arc<Mutex<HubState>>,
    batch_interval: Duration,
    max_flush_interval: Duration,
    overflow_bytes: usize,
    tail_bytes: usize,
}

impl Default for CommandOutputHub {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandOutputHub {
    pub fn new() -> Self {
        Self::with_intervals(
            Duration::from_millis(COMMAND_OUTPUT_FRAME_INTERVAL_MS),
            Duration::from_millis(COMMAND_OUTPUT_REPLACE_INTERVAL_MS),
        )
    }

    pub fn with_intervals(batch_interval: Duration, max_flush_interval: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(HubState {
                next_sub_id: 1,
                activity: ActivityLog::default(),
                live_lru: BoundedLru::new(MAX_LIVE_COMMANDS),
                live: HashMap::new(),
                finished_lru: BoundedLru::new(MAX_FINISHED_COMMANDS),
                finished: HashMap::new(),
                subscribers: HashMap::new(),
            })),
            batch_interval,
            max_flush_interval,
            overflow_bytes: COMMAND_OUTPUT_OVERFLOW_BYTES,
            tail_bytes: TERMINAL_OUTPUT_TAIL_BYTES,
        }
    }

    /// Pushes a live stdout/stderr delta and flushes any subscriber whose 100ms batch or 500ms cap elapsed.
    pub fn push_delta(&self, key: CommandOutputKey, delta: &str, now: Instant) {
        if delta.is_empty() {
            return;
        }
        let mut state = self.state.lock();
        state.activity.observe(&key, delta, false);
        self.append_locked(&mut state, key, delta, now, false);
    }

    fn append_locked(
        &self,
        guard: &mut HubState,
        key: CommandOutputKey,
        delta: &str,
        now: Instant,
        replace: bool,
    ) {
        guard.touch_live(&key);
        let HubState {
            live, subscribers, ..
        } = guard;
        let tail = live.entry(key.clone()).or_insert_with(TailBuffer::new);
        if replace {
            *tail = TailBuffer::new();
        }
        let subs_opt = subscribers.get_mut(&key);
        let share = !replace
            && delta.len() > ACTIVE_CHUNK_BYTES
            && delta.len() <= self.overflow_bytes
            && subs_opt
                .as_ref()
                .is_some_and(|s| s.iter().any(|x| !x.needs_replace));
        let mut shared_delta: Option<Arc<str>> = share.then(|| Arc::from(delta));
        tail.append(delta, self.tail_bytes, shared_delta.as_ref());
        if let Some(subs) = subs_opt {
            subs.retain_mut(|slot| {
                if replace || slot.pending_bytes + delta.len() > self.overflow_bytes {
                    slot.clear_pending();
                    slot.needs_replace = true;
                } else if !slot.needs_replace {
                    let chunk = Arc::clone(shared_delta.get_or_insert_with(|| Arc::from(delta)));
                    slot.pending_bytes += chunk.len();
                    slot.pending_append.push(chunk);
                }
                if slot.first_pending_at.is_none() {
                    slot.first_pending_at = Some(now);
                    slot.queue.notify.notify_one();
                }
                flush_slot_if_due(
                    slot,
                    tail,
                    now,
                    self.batch_interval,
                    self.max_flush_interval,
                    false,
                )
            });
            if subs.is_empty() {
                subscribers.remove(&key);
            }
        }
    }

    /// Flushes all pending deltas whose 100ms batch window or 500ms max-flush window has elapsed.
    pub fn flush_due(&self, now: Instant, force_all: bool) {
        let mut guard = self.state.lock();
        if guard.subscribers.is_empty() {
            return;
        }
        let HubState {
            live,
            finished,
            subscribers,
            ..
        } = &mut *guard;
        let keys: Vec<CommandOutputKey> = subscribers.keys().cloned().collect();
        for key in keys {
            let Some(tail) = live.get_mut(&key).or_else(|| finished.get_mut(&key)) else {
                continue;
            };
            if let Some(subs) = subscribers.get_mut(&key) {
                subs.retain_mut(|slot| {
                    flush_slot_if_due(
                        slot,
                        tail,
                        now,
                        self.batch_interval,
                        self.max_flush_interval,
                        force_all,
                    )
                });
                if subs.is_empty() {
                    subscribers.remove(&key);
                }
            }
        }
    }

    /// Marks command finished, flushes remaining buffered output with `running = false`, and moves to finished LRU.
    pub fn mark_finished(&self, key: CommandOutputKey, fallback_output: Option<&str>) {
        self.finish_locked(&mut self.state.lock(), key, fallback_output, false);
    }

    fn finish_locked(
        &self,
        guard: &mut HubState,
        key: CommandOutputKey,
        fallback_output: Option<&str>,
        replace: bool,
    ) {
        guard.activity.remove(&key);
        guard.live_lru.remove(&key);
        let mut tail = guard.live.remove(&key).unwrap_or_default();
        if replace {
            tail = TailBuffer::default();
        }
        let use_fallback = tail.is_empty() && fallback_output.is_some_and(|text| !text.is_empty());
        if use_fallback && let Some(text) = fallback_output {
            tail.append(text, self.tail_bytes, None);
        }
        tail.running = false;
        let truncated = tail.truncated;
        if let Some(subs) = guard.subscribers.remove(&key) {
            for mut slot in subs {
                slot.queue.push_terminal(
                    replace || use_fallback || slot.needs_replace,
                    || Frame {
                        kind: CommandOutputFrameKind::Append,
                        text: take_pending(&mut slot.pending_append, &mut slot.pending_bytes),
                        truncated,
                        running: false,
                    },
                    || tail.snapshot_frame(),
                );
                slot.clear_pending();
            }
        }
        guard.finished_lru.remove(&key);
        if let Some((evicted, _)) = guard.finished_lru.insert(key.clone(), ()) {
            guard.finished.remove(&evicted);
        }
        guard.finished.insert(key, tail);
    }

    pub fn snapshot(&self, key: &CommandOutputKey) -> Option<CommandOutputFrame> {
        let mut guard = self.state.lock();
        let HubState { live, finished, .. } = &mut *guard;
        live.get_mut(key)
            .or_else(|| finished.get_mut(key))
            .map(|t| t.snapshot_frame().into_public())
    }

    pub fn subscribe(&self, key: CommandOutputKey, now: Instant) -> CommandOutputSubscription {
        self.subscribe_locked(&mut self.state.lock(), key, now)
    }

    fn subscribe_locked(
        &self,
        guard: &mut HubState,
        key: CommandOutputKey,
        now: Instant,
    ) -> CommandOutputSubscription {
        let queue = Arc::new(SubscriberQueue::default());
        let _ = guard.live_lru.get(&key);
        let _ = guard.finished_lru.get(&key);
        let sub_id = guard.next_sub_id;
        guard.next_sub_id = guard.next_sub_id.saturating_add(1);
        if let Some(finished) = guard.finished.get_mut(&key) {
            queue.push_replace(finished.snapshot_frame(), true);
        } else {
            let initial_sent = guard.live.get_mut(&key).map(|live| {
                queue.push_replace(live.snapshot_frame(), false);
                now
            });
            guard
                .subscribers
                .entry(key.clone())
                .or_default()
                .push(SubscriberSlot {
                    id: sub_id,
                    queue: Arc::clone(&queue),
                    pending_append: Vec::new(),
                    pending_bytes: 0,
                    needs_replace: false,
                    first_pending_at: None,
                    last_sent_at: initial_sent,
                });
        }
        CommandOutputSubscription {
            key,
            sub_id,
            queue,
            hub: self.clone(),
        }
    }
}

fn flush_slot_if_due(
    slot: &mut SubscriberSlot,
    tail: &mut TailBuffer,
    now: Instant,
    batch_interval: Duration,
    max_flush_interval: Duration,
    force: bool,
) -> bool {
    if slot.queue.is_disconnected() {
        return false;
    }
    if !slot.needs_replace && slot.pending_append.is_empty() {
        return true;
    }
    let min_interval = if slot.needs_replace {
        max_flush_interval
    } else {
        batch_interval
    };
    let since_last = slot
        .last_sent_at
        .map_or(min_interval, |t| now.saturating_duration_since(t));
    let since_first = slot
        .first_pending_at
        .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
    if !force && since_last < min_interval && since_first < max_flush_interval {
        return true;
    }
    let outcome = if slot.needs_replace {
        slot.needs_replace = false;
        slot.clear_pending();
        slot.queue.push_replace(tail.snapshot_frame(), false)
    } else {
        let (pending, bytes, trunc, run) = (
            &mut slot.pending_append,
            &mut slot.pending_bytes,
            tail.truncated,
            tail.running,
        );
        slot.queue.try_push_append(|| Frame {
            kind: CommandOutputFrameKind::Append,
            text: take_pending(pending, bytes),
            truncated: trunc,
            running: run,
        })
    };
    match outcome {
        PushRes::Pushed => {
            slot.first_pending_at = None;
            slot.last_sent_at = Some(now);
            true
        }
        PushRes::Full => {
            slot.needs_replace = true;
            slot.clear_pending();
            true
        }
        PushRes::Disconnected => false,
    }
}

fn take_pending(chunks: &mut Vec<Arc<str>>, total_bytes: &mut usize) -> Arc<str> {
    let bytes = std::mem::take(total_bytes);
    if chunks.is_empty() {
        return Arc::from("");
    }
    if chunks.len() == 1
        && let Some(only) = chunks.pop()
    {
        chunks.shrink_to_fit();
        return only;
    }
    let mut out = String::with_capacity(bytes);
    for chunk in chunks.drain(..) {
        out.push_str(&chunk);
    }
    chunks.shrink_to_fit();
    Arc::from(out)
}
