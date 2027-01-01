//! Tombstone ring for closed terminals so reconnects never respawn them.

use std::collections::{HashSet, VecDeque};

use serde::{Deserialize, Serialize};

pub const DEFAULT_CLOSED_RING_CAPACITY: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TerminalSessionKey {
    pub thread_id: String,
    pub terminal_id: String,
}

impl TerminalSessionKey {
    pub fn new(thread_id: impl Into<String>, terminal_id: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.into(),
            terminal_id: terminal_id.into(),
        }
    }
}

/// Bounded ring of closed terminal tombstones so reconnects never respawn closed terminals.
#[derive(Debug)]
pub struct ClosedTerminals {
    capacity: usize,
    entries: HashSet<TerminalSessionKey>,
    order: VecDeque<TerminalSessionKey>,
}

impl Default for ClosedTerminals {
    fn default() -> Self {
        Self::new(DEFAULT_CLOSED_RING_CAPACITY)
    }
}

impl ClosedTerminals {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn add(&mut self, thread_id: impl Into<String>, terminal_id: impl Into<String>) {
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        if self.entries.insert(key.clone()) {
            self.order.push_back(key);
            while self.order.len() > self.capacity {
                if let Some(evicted) = self.order.pop_front() {
                    self.entries.remove(&evicted);
                }
            }
        }
    }

    pub fn reopen(&mut self, thread_id: &str, terminal_id: &str) -> bool {
        let key = TerminalSessionKey::new(thread_id, terminal_id);
        let removed = self.entries.remove(&key);
        if removed {
            self.order.retain(|item| item != &key);
        }
        removed
    }

    pub fn has(&self, thread_id: &str, terminal_id: &str) -> bool {
        let specific = TerminalSessionKey::new(thread_id, terminal_id);
        let deleted_thread = TerminalSessionKey::new(thread_id, "");
        self.entries.contains(&specific) || self.entries.contains(&deleted_thread)
    }

    pub fn mark_thread_deleted(&mut self, thread_id: &str) {
        self.entries.retain(|k| !(k.thread_id == thread_id && !k.terminal_id.is_empty()));
        self.order.retain(|k| !(k.thread_id == thread_id && !k.terminal_id.is_empty()));
        self.add(thread_id, "");
    }
}
