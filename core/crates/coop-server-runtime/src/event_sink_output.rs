//! Apply committed turn-item snapshots and wake only receivers with pending output.
use super::*;
use coop_contracts::OrchestrationDomainEvent;
use coop_orchestrator::wire_projection::MAX_ON_DEMAND_BYTES;
use serde_json::Value;

impl CommandOutputHub {
    pub(crate) fn publish(&self, event: &OrchestrationDomainEvent) {
        let thread = &event.base.thread_id;
        match event.event_type.as_str() {
            "thread.deleted" => self.state.lock().remove_thread(thread),
            "turn-item.updated" | "turn_item.updated" => {
                let item = &event.payload;
                let id = item["id"].as_str().unwrap_or(&event.base.id);
                let key = CommandOutputKey::new(thread, id);
                if key.matches_item(item) {
                    self.apply_item(&mut self.state.lock(), key, item, true);
                } else {
                    self.state.lock().remove_item(&key);
                }
            }
            _ => {}
        }
    }

    // Provider snapshots are cumulative, but a provider may rewrite even the final output.
    // Compare only a complete retained prefix. A shifted tail always needs a replacement.
    fn apply_item(
        &self,
        state: &mut HubState,
        key: CommandOutputKey,
        item: &Value,
        published: bool,
    ) {
        let output = item["output"].as_str().unwrap_or_default();
        let bounded;
        let output = if output.len() > MAX_ON_DEMAND_BYTES {
            bounded = coop_primitives::truncate_for_transport(output, MAX_ON_DEMAND_BYTES).0;
            &bounded
        } else {
            output
        };
        if !matches!(
            item["status"].as_str(),
            Some("pending" | "waiting" | "running" | "starting" | "queued" | "in_progress")
        ) {
            self.finish_locked(state, key, Some(output), true);
            return;
        }
        // A cold subscription can read an older projection. Only publication can
        // advance activity or overwrite a newer buffered lock indication.
        if published {
            state
                .activity
                .observe(&key, item["output"].as_str().unwrap_or_default(), true);
        }
        self.running(state, key, output);
    }

    // Between durable provider snapshots a burst can stop before the next write is due.
    // Eviction drops the tail but leaves established readers. Settlement and deletion
    // drop both, so late text cannot reopen a command or a deleted thread.
    pub(crate) fn buffered_output(&self, thread: &str, item: &Value) {
        if item["type"] != "command_execution" {
            return;
        }
        let (Some(id), Some(output)) = (item["id"].as_str(), item["output"].as_str()) else {
            return;
        };
        let key = CommandOutputKey::new(thread, id);
        let mut state = self.state.lock();
        let established = state
            .subscribers
            .get(&key)
            .is_some_and(|slots| slots.iter().any(|slot| slot.last_sent_at.is_some()));
        if !key.matches_item(item) {
            return;
        }
        let has_tail = state.live.contains_key(&key) || established;
        if has_tail || state.activity.contains(&key) {
            state.activity.observe(&key, output, true);
        }
        if has_tail {
            self.running(&mut state, key, output);
        }
    }

    fn running(&self, state: &mut HubState, key: CommandOutputKey, output: &str) {
        let now = Instant::now();
        if output.len() <= self.tail_bytes
            && let Some(tail) = state.live.get(&key)
            && !tail.truncated
            && let Some(delta) = tail.suffix(output)
        {
            if !delta.is_empty() {
                self.append_locked(state, key, delta, now, false);
            }
            return;
        }
        self.append_locked(state, key, output, now, true);
    }

    /// Register against the projected row while the caller holds the sink's publish lane.
    pub fn subscribe_projected(
        &self,
        key: CommandOutputKey,
        item: &Value,
    ) -> Option<CommandOutputSubscription> {
        if !key.matches_item(item) {
            return None;
        }
        let mut state = self.state.lock();
        // A provider can restore an evicted live tail while the cold SQL read is in flight.
        if !state.live.contains_key(&key) && !state.finished.contains_key(&key) {
            self.apply_item(&mut state, key.clone(), item, false);
        }
        Some(self.subscribe_locked(&mut state, key, Instant::now()))
    }
}

impl CommandOutputKey {
    fn matches_item(&self, item: &Value) -> bool {
        item["type"] == "command_execution"
            && item["threadId"]
                .as_str()
                .is_none_or(|id| id == self.thread_id)
            && item["id"].as_str().is_none_or(|id| id == self.item_id)
    }
}

impl HubState {
    pub(super) fn touch_live(&mut self, key: &CommandOutputKey) {
        if self.live_lru.get(key).is_some() {
            return;
        }
        self.finished.remove(key);
        self.finished_lru.remove(key);
        if let Some((old, ())) = self.live_lru.insert(key.clone(), ())
            && let Some(mut tail) = self.live.remove(&old)
            && let Some(slots) = self.subscribers.get_mut(&old)
        {
            // No timer may be left waiting for a discarded tail. The next cumulative
            // snapshot for this key will reestablish the baseline with a Replace.
            for slot in slots {
                if slot.first_pending_at.take().is_some() {
                    slot.clear_pending();
                    slot.needs_replace = false;
                    slot.queue.push_replace(tail.snapshot_frame(), false);
                }
            }
        }
    }

    fn remove_item(&mut self, key: &CommandOutputKey) {
        self.activity.remove(key);
        self.live.remove(key);
        self.live_lru.remove(key);
        self.finished.remove(key);
        self.finished_lru.remove(key);
        if let Some(slots) = self.subscribers.remove(key) {
            for slot in slots {
                let mut state = slot.queue.state.lock();
                state.frames.clear();
                state.producer_closed = true;
                drop(state);
                slot.queue.notify.notify_one();
            }
        }
    }

    fn remove_thread(&mut self, thread: &str) {
        self.activity.remove_thread(thread);
        let keys: Vec<_> = self
            .live
            .keys()
            .chain(self.finished.keys())
            .chain(self.subscribers.keys())
            .filter(|key| key.thread_id == thread)
            .cloned()
            .collect();
        for key in keys {
            self.remove_item(&key);
        }
    }
}

impl CommandOutputSubscription {
    // Arm one deadline on the first pending byte. An idle subscription sleeps on Notify.
    pub(super) fn flush_pending(&self) -> Option<Instant> {
        let mut state = self.hub.state.lock();
        let HubState {
            live, subscribers, ..
        } = &mut *state;
        let slot = subscribers
            .get_mut(&self.key)?
            .iter_mut()
            .find(|s| s.id == self.sub_id)?;
        slot.first_pending_at?;
        let tail = live.get_mut(&self.key)?;
        let batch = self.hub.batch_interval;
        let cap = self.hub.max_flush_interval;
        let now = tokio::time::Instant::now().into_std();
        flush_slot_if_due(slot, tail, now, batch, cap, false);
        let first = slot.first_pending_at?;
        let interval = if slot.needs_replace { cap } else { batch };
        Some((first + cap).min(slot.last_sent_at.unwrap_or(first) + interval))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicted_reader_recovers_buffered_bytes_during_a_cold_read() -> Result<(), &'static str> {
        let hub = CommandOutputHub::with_intervals(Duration::ZERO, Duration::ZERO);
        let key = CommandOutputKey::new("thread", "cmd");
        let old = serde_json::json!({
            "threadId":"thread", "type":"command_execution", "id":"cmd",
            "status":"running", "output":"before"
        });
        let mut first = hub
            .subscribe_projected(key.clone(), &old)
            .ok_or("initial subscription")?;
        assert_eq!(first.try_recv().ok_or("baseline")?.text, "before");
        for i in 0..MAX_LIVE_COMMANDS {
            hub.push_delta(
                CommandOutputKey::new("other", format!("cmd-{i}")),
                "text",
                Instant::now(),
            );
        }
        assert!(hub.snapshot(&key).is_none());
        let mut latest = old.clone();
        latest["output"] = Value::from("before and after");
        hub.buffered_output("thread", &latest);
        let update = first.try_recv().ok_or("eviction recovery")?;
        assert_eq!(update.kind, CommandOutputFrameKind::Replace);
        assert_eq!(update.text, "before and after");
        let mut second = hub
            .subscribe_projected(key.clone(), &old)
            .ok_or("cold subscription")?;
        assert_eq!(second.try_recv().ok_or("reconnect")?.text, update.text);
        assert!(first.try_recv().is_none());
        hub.state.lock().remove_thread("thread");
        hub.buffered_output("thread", &latest);
        assert!(hub.snapshot(&key).is_none());
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn evicted_publication_keeps_buffered_progress_without_a_viewer() {
    use coop_contracts::EventBase;
    let hub = CommandOutputHub::new();
    let key = CommandOutputKey::new("t", "cmd");
    let ids = ["cmd".to_owned()].into();
    let activity = || hub.activity("t", &ids);
    let mut event = OrchestrationDomainEvent {
        base: EventBase {
            id: "event".into(),
            thread_id: "t".into(),
            run_id: None,
            node_id: None,
            driver: None,
            provider_instance_id: None,
            raw_event_id: None,
            occurred_at: "2026-01-01T00:00:00Z".into(),
        },
        event_type: "turn-item.updated".into(),
        payload: serde_json::json!({
            "type":"command_execution","id":"cmd","status":"running","output":"Blocking wai"
        }),
    };
    hub.publish(&event);
    let evict_tail = || {
        for index in 0..MAX_LIVE_COMMANDS {
            hub.push_delta(
                CommandOutputKey::new("other", index.to_string()),
                "x",
                Instant::now(),
            );
        }
        assert!(hub.snapshot(&key).is_none());
    };
    evict_tail();
    let mut buffered = event.payload.clone();
    buffered["output"] = Value::from("Blocking waiting for file lock\n");
    hub.buffered_output("t", &buffered);
    let quiet = activity();
    assert_eq!(quiet.waiting, Some(CommandWait::BuildLock));
    assert!(hub.snapshot(&key).is_none());
    drop(hub.subscribe_projected(key.clone(), &event.payload));
    assert_eq!(activity(), quiet);
    hub.buffered_output("t", &buffered);
    assert_eq!(activity(), quiet);
    buffered["output"] = Value::from("Compiling");
    hub.buffered_output("t", &buffered);
    assert_eq!(activity().waiting, None);
    event.payload["output"] = Value::from("waiting for file lock");
    hub.publish(&event);
    assert_eq!(activity().waiting, Some(CommandWait::BuildLock));
    for status in ["completed", "failed", "cancelled", "interrupted"] {
        event.payload["status"] = Value::from(status);
        hub.publish(&event);
        hub.buffered_output("t", &buffered);
        assert_eq!(activity(), CommandActivity::default());
        event.payload["status"] = Value::from("running");
        hub.publish(&event);
        assert_eq!(activity().waiting, Some(CommandWait::BuildLock));
    }
    event.payload["type"] = Value::from("dynamic_tool");
    hub.publish(&event);
    assert_eq!(activity(), CommandActivity::default());
    event.payload["type"] = Value::from("command_execution");
    hub.publish(&event);
    evict_tail();
    event.event_type = "thread.deleted".into();
    hub.publish(&event);
    hub.buffered_output("t", &buffered);
    assert_eq!(activity(), CommandActivity::default());
}
