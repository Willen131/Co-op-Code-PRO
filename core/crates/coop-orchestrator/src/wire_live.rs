//! @layer L2
//! @purpose 32-entry LiveBodyDeduper and 50ms LiveEventCoalescer with strict ordering guard
//! @invariants Zero I/O; inherited rows never deduped; identity switch clears coalescing table
//! @public-surface LiveBodyDeduper, SequencedLiveEvent, LiveEventCoalescer

use std::collections::{HashMap, VecDeque};

use coop_contracts::OrchestrationDomainEvent;
use serde_json::Value;

use crate::projection::ThreadProjection;
use crate::wire_projection::{
    COALESCE_WINDOW_MS, LIVE_DEDUPE_MEMORY, MAX_PENDING_COALESCE_UPDATES,
};

#[derive(Debug, Clone)]
struct LruMap<V> {
    cap: usize,
    order: VecDeque<String>,
    entries: HashMap<String, V>,
}

impl<V> LruMap<V> {
    fn new(cap: usize) -> Self {
        Self { cap: cap.max(1), order: VecDeque::new(), entries: HashMap::new() }
    }

    fn get(&self, key: &str) -> Option<&V> {
        self.entries.get(key)
    }

    fn insert(&mut self, key: String, value: V) {
        if self.entries.contains_key(&key) {
            self.order.retain(|k| k != &key);
        } else if self.entries.len() >= self.cap
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// 32-entry per-entity LRU live body deduper (`WireProjection.ts:makeLiveBodyDeduper`).
#[derive(Debug, Clone)]
pub struct LiveBodyDeduper {
    message_text: LruMap<String>,
    checkpoint_files: LruMap<Value>,
    subagents: LruMap<(String, Option<String>)>,
}

impl Default for LiveBodyDeduper {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveBodyDeduper {
    pub fn new() -> Self {
        Self::with_capacity(LIVE_DEDUPE_MEMORY)
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            message_text: LruMap::new(cap),
            checkpoint_files: LruMap::new(cap),
            subagents: LruMap::new(cap),
        }
    }

    pub fn tracked_counts(&self) -> (usize, usize, usize) {
        (self.message_text.len(), self.checkpoint_files.len(), self.subagents.len())
    }

    pub fn seed_from_projection(&mut self, projection: &ThreadProjection) {
        for msg in &projection.messages {
            if let (Some(id), Some(text)) = (msg.get("id").and_then(Value::as_str), msg.get("text").and_then(Value::as_str))
                && !text.is_empty()
            {
                self.message_text.insert(id.to_owned(), text.to_owned());
            }
        }
        for cp in &projection.checkpoints {
            if let (Some(id), Some(files)) = (cp.get("id").and_then(Value::as_str), cp.get("files").filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))) {
                self.checkpoint_files.insert(id.to_owned(), files.clone());
            }
        }
        for sub in &projection.subagents {
            if let Some(id) = sub.get("id").and_then(Value::as_str) {
                let prompt = sub.get("prompt").and_then(Value::as_str).unwrap_or("").to_owned();
                let result = sub.get("result").and_then(Value::as_str).map(str::to_owned);
                self.subagents.insert(id.to_owned(), (prompt, result));
            }
        }
    }
}

impl LiveBodyDeduper {
    pub fn dedupe_live_event(&mut self, event: &OrchestrationDomainEvent) -> OrchestrationDomainEvent {
        let mut next = event.clone();
        match event.event_type.as_str() {
            "message.updated" => {
                if let (Some(id), Some(text)) = (
                    event.payload.get("id").and_then(Value::as_str),
                    event.payload.get("text").and_then(Value::as_str),
                ) && !text.is_empty()
                {
                    self.message_text.insert(id.to_owned(), text.to_owned());
                }
            }
            "checkpoint.captured" => {
                if let (Some(id), Some(files)) = (
                    event.payload.get("id").and_then(Value::as_str),
                    event.payload.get("files").filter(|v| v.as_array().is_some_and(|a| !a.is_empty())),
                ) {
                    self.checkpoint_files.insert(id.to_owned(), files.clone());
                }
            }
            "subagent.updated" => {
                if let Some(obj) = next.payload.as_object_mut()
                    && let Some(id) = obj.get("id").and_then(Value::as_str).map(str::to_owned)
                {
                    let prompt = obj.get("prompt").and_then(Value::as_str).unwrap_or("").to_owned();
                    let result = obj.get("result").and_then(Value::as_str).map(str::to_owned);
                    if let Some((prev_prompt, prev_result)) = self.subagents.get(&id).cloned() {
                        if !prompt.is_empty() && prompt == prev_prompt {
                            obj.insert(String::from("prompt"), Value::String(String::new()));
                            obj.insert(String::from("promptOmitted"), Value::Bool(true));
                        }
                        if result.is_some() && result == prev_result {
                            obj.insert(String::from("result"), Value::Null);
                            obj.insert(String::from("resultOmitted"), Value::Bool(true));
                        }
                    }
                    self.subagents.insert(id, (prompt, result));
                }
            }
            "turn-item.updated" => self.dedupe_turn_item_payload(&event.base.thread_id, &mut next.payload),
            _ => {}
        }
        next
    }

    fn dedupe_turn_item_payload(&self, thread_id: &str, payload: &mut Value) {
        let Some(obj) = payload.as_object_mut() else { return };
        let visibility = obj.get("visibility").and_then(Value::as_str);
        let source_thread = obj.get("sourceThreadId").and_then(Value::as_str);
        if visibility.is_some_and(|v| v != "local") && source_thread.is_some_and(|s| s != thread_id) {
            return;
        }
        match obj.get("type").and_then(Value::as_str) {
            Some("user_message" | "assistant_message") => {
                if let (Some(mid), Some(text)) = (
                    obj.get("messageId").and_then(Value::as_str),
                    obj.get("text").and_then(Value::as_str),
                ) && !text.is_empty()
                    && self.message_text.get(mid).is_some_and(|prev| prev == text)
                {
                    obj.insert(String::from("text"), Value::String(String::new()));
                    obj.insert(String::from("textOmitted"), Value::Bool(true));
                }
            }
            Some("checkpoint") => {
                if let (Some(cid), Some(files)) = (
                    obj.get("checkpointId").and_then(Value::as_str),
                    obj.get("files").filter(|v| v.as_array().is_some_and(|a| !a.is_empty())),
                ) && self.checkpoint_files.get(cid).is_some_and(|prev| prev == files)
                {
                    obj.insert(String::from("files"), Value::Array(Vec::new()));
                    obj.insert(String::from("filesOmitted"), Value::Bool(true));
                }
            }
            Some("subagent") => {
                if let Some(sid) = obj.get("subagentId").and_then(Value::as_str)
                    && let Some((prev_prompt, prev_result)) = self.subagents.get(sid)
                {
                    if obj.get("prompt").and_then(Value::as_str).is_some_and(|p| !p.is_empty() && p == prev_prompt) {
                        obj.insert(String::from("prompt"), Value::String(String::new()));
                        obj.insert(String::from("promptOmitted"), Value::Bool(true));
                    }
                    if obj.get("result").and_then(Value::as_str).map(str::to_owned) == *prev_result && prev_result.is_some() {
                        obj.insert(String::from("result"), Value::Null);
                        obj.insert(String::from("resultOmitted"), Value::Bool(true));
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SequencedLiveEvent {
    pub sequence: u64,
    pub received_at_ms: i64,
    pub event: OrchestrationDomainEvent,
}

/// 50ms live event coalescer with strict ordering guard (`ThreadLiveEventCoalescer.ts:18-287`).
#[derive(Debug, Clone, Default)]
pub struct LiveEventCoalescer {
    window_start_ms: Option<i64>,
    pending: Vec<SequencedLiveEvent>,
    latest_by_key: HashMap<String, usize>,
    last_key_by_event_type: HashMap<String, String>,
}

impl LiveEventCoalescer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn coalescible_key(event: &OrchestrationDomainEvent) -> Option<String> {
        let entity_id = event.payload.get("id").and_then(Value::as_str)?;
        let run_id = event.base.run_id.as_deref().unwrap_or("");
        match event.event_type.as_str() {
            "message.updated" => {
                let ok = event.payload.get("role").and_then(Value::as_str) == Some("assistant")
                    && event.payload.get("streaming").and_then(Value::as_bool) == Some(true);
                ok.then(|| format!("{}\0{}\0message.updated\0{}", event.base.thread_id, run_id, entity_id))
            }
            "turn-item.updated" => {
                let status = event.payload.get("status").and_then(Value::as_str);
                let item_type = event.payload.get("type").and_then(Value::as_str)?;
                let eligible = status == Some("running")
                    && match item_type {
                        "assistant_message" | "reasoning" => {
                            event.payload.get("streaming").and_then(Value::as_bool) == Some(true)
                        }
                        "command_execution" | "file_change" | "file_search" | "web_search"
                        | "dynamic_tool" => true,
                        _ => false,
                    };
                eligible.then(|| format!("{}\0{}\0turn-item.updated\0{}\0{}", event.base.thread_id, run_id, item_type, entity_id))
            }
            _ => None,
        }
    }

    pub fn push(&mut self, item: SequencedLiveEvent) -> Vec<SequencedLiveEvent> {
        let mut emitted = Vec::new();
        if let Some(start) = self.window_start_ms
            && item.received_at_ms.saturating_sub(start) >= COALESCE_WINDOW_MS
        {
            emitted.extend(self.flush());
        }
        let Some(key) = Self::coalescible_key(&item.event) else {
            self.latest_by_key.clear();
            self.last_key_by_event_type.clear();
            self.pending.push(item);
            emitted.extend(self.flush());
            return emitted;
        };
        if let Some(prev_key) = self.last_key_by_event_type.get(&item.event.event_type)
            && prev_key != &key
        {
            self.latest_by_key.clear();
            self.last_key_by_event_type.clear();
        }
        if self.window_start_ms.is_none() {
            self.window_start_ms = Some(item.received_at_ms);
        }
        if let Some(&idx) = self.latest_by_key.get(&key) {
            if let Some(slot) = self.pending.get_mut(idx) {
                *slot = item;
            }
        } else {
            let idx = self.pending.len();
            self.last_key_by_event_type.insert(item.event.event_type.clone(), key.clone());
            self.latest_by_key.insert(key, idx);
            self.pending.push(item);
        }
        if self.pending.len() >= MAX_PENDING_COALESCE_UPDATES {
            emitted.extend(self.flush());
        }
        emitted
    }

    pub fn flush_if_due(&mut self, now_ms: i64) -> Vec<SequencedLiveEvent> {
        if let Some(start) = self.window_start_ms
            && now_ms.saturating_sub(start) >= COALESCE_WINDOW_MS
        {
            return self.flush();
        }
        Vec::new()
    }

    pub fn flush(&mut self) -> Vec<SequencedLiveEvent> {
        self.window_start_ms = None;
        self.latest_by_key.clear();
        self.last_key_by_event_type.clear();
        std::mem::take(&mut self.pending)
    }
}
