//! @layer L2
//! @purpose Derived row offsets for projection replay
//! @invariants First matching ID wins; missing or non-string IDs always append

use std::collections::HashMap;

use serde_json::Value;

use super::types::ProjectedTurnItem;

#[derive(Debug, Default)]
pub(super) struct ProjectionIndexes {
    pub pull_requests: RowIndex,
    pub issues: RowIndex,
    pub messages: RowIndex,
    pub runs: RowIndex,
    pub run_attempts: RowIndex,
    pub nodes: RowIndex,
    pub provider_sessions: RowIndex,
    pub provider_threads: RowIndex,
    pub provider_turns: RowIndex,
    pub turn_items: RowIndex,
    pub visible_turn_items: RowIndex<(String, String)>,
    pub checkpoints: RowIndex,
    pub checkpoint_scopes: RowIndex,
    pub runtime_requests: RowIndex,
    pub subagents: RowIndex,
    pub plans: RowIndex,
    pub context_handoffs: RowIndex,
    pub context_transfers: RowIndex,
}

// Derived offsets are neither projection state nor needed by read-only wire clones.
impl PartialEq for ProjectionIndexes {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Clone for ProjectionIndexes {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[derive(Debug, Default)]
pub(super) struct RowIndex<K = String> {
    offsets: HashMap<K, usize>,
    // Duplicates and anonymous rows make offsets.len() unsuitable for freshness checks.
    indexed_len: usize,
}

fn id(row: &Value) -> Option<&str> {
    row.get("id").and_then(Value::as_str)
}

impl RowIndex {
    pub fn find(&mut self, rows: &[Value], key: Option<&str>) -> Option<usize> {
        if self.indexed_len == rows.len() {
            let &i = self.offsets.get(key?)?;
            if id(&rows[i]) == key {
                return Some(i);
            }
        }
        self.offsets.clear();
        for (i, row) in rows.iter().enumerate() {
            if let Some(key) = id(row) {
                self.offsets.entry(key.to_owned()).or_insert(i);
            }
        }
        self.indexed_len = rows.len();
        self.offsets.get(key?).copied()
    }

    pub fn upsert(&mut self, rows: &mut Vec<Value>, incoming: &Value) {
        self.merge(rows, incoming, |_, value| value.clone());
    }

    pub fn merge(
        &mut self,
        rows: &mut Vec<Value>,
        incoming: &Value,
        merge: impl FnOnce(Option<&Value>, &Value) -> Value,
    ) {
        let key = id(incoming);
        if let Some(i) = self.find(rows, key) {
            rows[i] = merge(Some(&rows[i]), incoming);
            return;
        }
        if let Some(key) = key {
            self.offsets.insert(key.to_owned(), rows.len());
        }
        rows.push(merge(None, incoming));
        self.indexed_len = rows.len();
    }
}

impl RowIndex<(String, String)> {
    pub fn upsert_visible(
        &mut self,
        rows: &mut Vec<ProjectedTurnItem>,
        item: &Value,
        thread: &str,
    ) {
        let Some(item_id) = id(item) else { return };
        let source = item
            .get("threadId")
            .and_then(Value::as_str)
            .unwrap_or(thread);
        let key = (source.to_owned(), item_id.to_owned());
        if self.indexed_len != rows.len()
            || self.offsets.get(&key).is_some_and(|&i| {
                rows[i].source_thread_id != source || rows[i].source_item_id != item_id
            })
        {
            self.offsets.clear();
            for (i, row) in rows.iter().enumerate() {
                self.offsets
                    .entry((row.source_thread_id.clone(), row.source_item_id.clone()))
                    .or_insert(i);
            }
            self.indexed_len = rows.len();
        }
        if let Some(&i) = self.offsets.get(&key) {
            rows[i].item = item.clone();
            return;
        }
        let position = rows.len();
        self.offsets.insert(key.clone(), position);
        rows.push(ProjectedTurnItem {
            position,
            visibility: String::from("local"),
            source_thread_id: key.0,
            source_item_id: key.1,
            item: item.clone(),
        });
        self.indexed_len = rows.len();
    }
}
