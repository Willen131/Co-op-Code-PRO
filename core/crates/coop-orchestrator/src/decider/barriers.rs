//! The event sink flushes pending projections before entering its single ordered
//! writer. Commands identify initial dependencies. Transaction planning discovers
//! additional affected threads, including attached side chats.
use super::CommandEnvelope;

impl CommandEnvelope {
    pub fn barrier_threads(&self) -> Vec<String> {
        let fields = &self.command.fields;
        let mut threads = Vec::new();
        let source = fields.get("sourceThreadId").and_then(|v| v.as_str());
        if let Some(id) = source {
            threads.push(id.to_owned());
        }
        if source != Some(self.thread_id.as_str()) {
            threads.push(self.thread_id.clone());
        }
        if let Some(ids) = fields.get("delegatedThreadIds").and_then(|v| v.as_array()) {
            threads.extend(ids.iter().filter_map(|v| v.as_str()).map(str::to_owned));
        }
        for key in ["targetThreadId", "parentThreadId", "childThreadId"] {
            if let Some(id) = fields.get(key).and_then(|v| v.as_str())
                && id != self.thread_id
                && Some(id) != source
            {
                threads.push(id.to_owned());
            }
        }
        threads
    }
}

/// The lineage walk records each parent before its children, including side chats.
/// Reverse that traversal only after the entire deletion set is confirmed.
pub fn deletion_execution_order(mut parent_first: Vec<String>) -> Vec<String> {
    parent_first.reverse();
    parent_first
}
