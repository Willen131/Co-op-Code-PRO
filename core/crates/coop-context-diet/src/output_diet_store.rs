//! @layer L2
//! @purpose LRU-bounded per-thread #ref_ snapshot store with 4 MiB head+tail clamping and lineage auth
//! @invariants 256-thread LRU, 4 MiB per-thread cap, collision-checked #ref_<8hex>, 32-hop cycle-safe auth
//! @public-surface OutputDietStore, StoreAndFoldInput, StoreAndFoldResult, ExpandRefInput, ExpandRefResult, ExpandCallerScope, ThreadDietSavings, can_read_owner_thread

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

use coop_primitives::ThreadId;
use parking_lot::Mutex;
use regex::RegexBuilder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::ContextDietError;
use crate::output_diet::{
    DEFAULT_OUTPUT_DIET_THRESHOLD_CHARS, FoldToolOutputInput, FoldToolOutputResult,
    estimate_tokens, fold_tool_output, strip_ansi_and_progress,
};

pub const DEFAULT_MAX_THREADS: usize = 256;
pub const DEFAULT_MAX_THREAD_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_LINEAGE_HOPS: usize = 32;
pub const DEFAULT_EXPAND_MAX_CHARS: usize = 8_000;
pub const MIN_EXPAND_MAX_CHARS: usize = 256;
pub const MAX_EXPAND_MAX_CHARS: usize = 32_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadDietSavings {
    pub saved_chars: usize,
    pub estimated_tokens_saved: usize,
}

#[derive(Debug, Clone)]
pub struct StoreAndFoldInput<'a> {
    pub thread_id: ThreadId,
    pub text: &'a str,
    pub tool_name: Option<&'a str>,
    pub command: Option<&'a str>,
    pub exit_code: Option<i32>,
    pub workspace_root: Option<&'a str>,
    pub threshold_chars: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreAndFoldResult {
    pub result: FoldToolOutputResult,
    pub ref_id: Option<String>,
    pub clamped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpandCallerScope {
    ExternalClient,
    Thread(ThreadId),
}

#[derive(Debug, Clone)]
pub struct ExpandRefInput<'a> {
    pub ref_id: &'a str,
    pub caller: ExpandCallerScope,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
    pub grep: Option<&'a str>,
    pub max_chars: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpandRefResult {
    pub ref_id: String,
    pub owner_thread_id: ThreadId,
    pub total_lines: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
    pub truncated: bool,
    pub clamped: bool,
}

struct StoredSnapshot {
    text: String,
    bytes: usize,
    clamped: bool,
}

#[derive(Default)]
struct ThreadBucket {
    order: VecDeque<String>,
    snapshots: HashMap<String, StoredSnapshot>,
    total_bytes: usize,
    savings: ThreadDietSavings,
}

struct StoreInner {
    thread_lru: VecDeque<ThreadId>,
    buckets: HashMap<ThreadId, ThreadBucket>,
    ref_index: HashMap<String, ThreadId>,
}

pub struct OutputDietStore {
    max_threads: usize,
    max_thread_bytes: usize,
    nonce: AtomicU64,
    inner: Mutex<StoreInner>,
}

impl Default for OutputDietStore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_THREADS, DEFAULT_MAX_THREAD_BYTES)
    }
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut idx = max_bytes.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, min_bytes: usize) -> usize {
    let mut idx = min_bytes.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn post_clean_char_count(raw: &str) -> usize {
    let cleaned = strip_ansi_and_progress(raw);
    let lines: Vec<&str> = cleaned.split('\n').collect();
    let mut result = Vec::with_capacity(lines.len());
    let mut idx = 0;
    while idx < lines.len() {
        let current = lines[idx];
        let mut count = 1;
        while idx + count < lines.len() && lines[idx + count] == current {
            count += 1;
        }
        result.push(current.to_owned());
        if count > 2 && !current.trim().is_empty() {
            result.push(format!("  ... (repeated {count} times)"));
        } else if count == 2 {
            result.push(current.to_owned());
        }
        idx += count;
    }
    result.join("\n").chars().count()
}

fn clamp_snapshot_to_budget(raw: &str, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (raw.to_owned(), false);
    }
    if max_bytes < 96 {
        let end = floor_char_boundary(raw, max_bytes);
        return (raw[..end].to_owned(), true);
    }
    let placeholder_marker = format!(
        "\n... [clamped {} bytes to fit {}-byte cap] ...\n",
        raw.len(),
        max_bytes
    );
    if max_bytes <= placeholder_marker.len() + 2 {
        let end = floor_char_boundary(raw, max_bytes);
        return (raw[..end].to_owned(), true);
    }
    let avail = max_bytes - placeholder_marker.len();
    let head_end = floor_char_boundary(raw, avail / 2);
    let tail_start = ceil_char_boundary(raw, raw.len().saturating_sub(avail - avail / 2));
    let omitted = tail_start.saturating_sub(head_end);
    let marker = format!("\n... [clamped {omitted} bytes to fit {max_bytes}-byte cap] ...\n");
    let mut out = String::with_capacity(head_end + marker.len() + (raw.len() - tail_start));
    out.push_str(&raw[..head_end]);
    out.push_str(&marker);
    out.push_str(&raw[tail_start..]);
    (out, true)
}

impl OutputDietStore {
    pub fn new(max_threads: usize, max_thread_bytes: usize) -> Self {
        Self {
            max_threads: max_threads.max(1),
            max_thread_bytes: max_thread_bytes.max(1),
            nonce: AtomicU64::new(1),
            inner: Mutex::new(StoreInner {
                thread_lru: VecDeque::new(),
                buckets: HashMap::new(),
                ref_index: HashMap::new(),
            }),
        }
    }

    fn allocate_ref_id(&self, inner: &StoreInner, thread_id: &ThreadId, text: &str) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        loop {
            let seq = self.nonce.fetch_add(1, Ordering::Relaxed);
            let mut hasher = Sha256::new();
            hasher.update(thread_id.as_str().as_bytes());
            hasher.update(seq.to_le_bytes());
            hasher.update(text.len().to_le_bytes());
            hasher.update(&text.as_bytes()[..text.len().min(64)]);
            let digest = hasher.finalize();
            let mut id = String::with_capacity(12);
            id.push_str("ref_");
            for &b in &digest[..4] {
                id.push(HEX[usize::from(b >> 4)] as char);
                id.push(HEX[usize::from(b & 0x0f)] as char);
            }
            if !inner.ref_index.contains_key(&id) {
                return id;
            }
        }
    }

    fn touch_thread(&self, inner: &mut StoreInner, thread_id: &ThreadId) {
        if let Some(pos) = inner.thread_lru.iter().position(|t| t == thread_id) {
            inner.thread_lru.remove(pos);
        }
        inner.thread_lru.push_back(thread_id.clone());
        inner.buckets.entry(thread_id.clone()).or_default();
        while inner.thread_lru.len() > self.max_threads {
            if let Some(oldest) = inner.thread_lru.pop_front()
                && let Some(bucket) = inner.buckets.remove(&oldest)
            {
                for ref_id in bucket.snapshots.keys() {
                    inner.ref_index.remove(ref_id);
                }
            }
        }
    }

    pub fn store_and_fold(&self, input: &StoreAndFoldInput<'_>) -> StoreAndFoldResult {
        let probe = fold_tool_output(&FoldToolOutputInput {
            text: input.text,
            tool_name: input.tool_name,
            command: input.command,
            exit_code: input.exit_code,
            workspace_root: input.workspace_root,
            threshold_chars: input.threshold_chars,
            ref_id: None,
        });
        if !probe.folded {
            return StoreAndFoldResult {
                result: probe,
                ref_id: None,
                clamped: false,
            };
        }

        let threshold = input
            .threshold_chars
            .unwrap_or(DEFAULT_OUTPUT_DIET_THRESHOLD_CHARS);
        if post_clean_char_count(input.text) <= threshold {
            let mut inner = self.inner.lock();
            self.touch_thread(&mut inner, &input.thread_id);
            if let Some(bucket) = inner.buckets.get_mut(&input.thread_id) {
                bucket.savings.saved_chars = bucket
                    .savings
                    .saved_chars
                    .saturating_add(probe.saved_chars);
                bucket.savings.estimated_tokens_saved =
                    estimate_tokens(bucket.savings.saved_chars);
            }
            return StoreAndFoldResult {
                result: probe,
                ref_id: None,
                clamped: false,
            };
        }

        let (stored_text, clamped) = clamp_snapshot_to_budget(input.text, self.max_thread_bytes);
        let stored_bytes = stored_text.len();

        let ref_id = {
            let mut inner = self.inner.lock();
            self.touch_thread(&mut inner, &input.thread_id);
            let ref_id = self.allocate_ref_id(&inner, &input.thread_id, &stored_text);
            let mut evicted_refs = Vec::new();
            if let Some(bucket) = inner.buckets.get_mut(&input.thread_id) {
                while bucket.total_bytes.saturating_add(stored_bytes) > self.max_thread_bytes {
                    let Some(oldest_ref) = bucket.order.pop_front() else {
                        break;
                    };
                    if let Some(old_snap) = bucket.snapshots.remove(&oldest_ref) {
                        bucket.total_bytes = bucket.total_bytes.saturating_sub(old_snap.bytes);
                    }
                    evicted_refs.push(oldest_ref);
                }
                bucket.order.push_back(ref_id.clone());
                bucket.snapshots.insert(
                    ref_id.clone(),
                    StoredSnapshot {
                        text: stored_text,
                        bytes: stored_bytes,
                        clamped,
                    },
                );
                bucket.total_bytes = bucket.total_bytes.saturating_add(stored_bytes);
            }
            for old in evicted_refs {
                inner.ref_index.remove(&old);
            }
            inner.ref_index.insert(ref_id.clone(), input.thread_id.clone());
            ref_id
        };

        let final_result = fold_tool_output(&FoldToolOutputInput {
            text: input.text,
            tool_name: input.tool_name,
            command: input.command,
            exit_code: input.exit_code,
            workspace_root: input.workspace_root,
            threshold_chars: input.threshold_chars,
            ref_id: Some(&ref_id),
        });
        let referenced = final_result.text.contains(&format!("#{ref_id}"));
        let mut inner = self.inner.lock();
        if !referenced {
            inner.ref_index.remove(&ref_id);
            if let Some(bucket) = inner.buckets.get_mut(&input.thread_id) {
                bucket.order.retain(|id| id != &ref_id);
                if let Some(removed) = bucket.snapshots.remove(&ref_id) {
                    bucket.total_bytes = bucket.total_bytes.saturating_sub(removed.bytes);
                }
            }
        }
        if let Some(bucket) = inner.buckets.get_mut(&input.thread_id) {
            bucket.savings.saved_chars = bucket
                .savings
                .saved_chars
                .saturating_add(final_result.saved_chars);
            bucket.savings.estimated_tokens_saved =
                estimate_tokens(bucket.savings.saved_chars);
        }
        StoreAndFoldResult {
            result: final_result,
            ref_id: referenced.then_some(ref_id),
            clamped: referenced && clamped,
        }
    }

    pub fn get_thread_savings(&self, thread_id: &ThreadId) -> ThreadDietSavings {
        let inner = self.inner.lock();
        inner
            .buckets
            .get(thread_id)
            .map(|b| b.savings.clone())
            .unwrap_or_default()
    }

    pub fn gc_thread(&self, thread_id: &ThreadId) {
        let mut inner = self.inner.lock();
        if let Some(pos) = inner.thread_lru.iter().position(|t| t == thread_id) {
            inner.thread_lru.remove(pos);
        }
        if let Some(bucket) = inner.buckets.remove(thread_id) {
            for ref_id in bucket.snapshots.keys() {
                inner.ref_index.remove(ref_id);
            }
        }
    }
}

pub fn can_read_owner_thread<F>(
    caller: &ExpandCallerScope,
    owner_thread_id: &ThreadId,
    mut parent_of: F,
) -> bool
where
    F: FnMut(&ThreadId) -> Option<ThreadId>,
{
    let caller_thread_id = match caller {
        ExpandCallerScope::ExternalClient => return true,
        ExpandCallerScope::Thread(tid) => tid,
    };
    if caller_thread_id == owner_thread_id {
        return true;
    }
    let mut current = owner_thread_id.clone();
    let mut seen = HashSet::new();
    seen.insert(current.clone());
    for _ in 0..MAX_LINEAGE_HOPS {
        let Some(parent) = parent_of(&current) else {
            return false;
        };
        if &parent == caller_thread_id {
            return true;
        }
        if !seen.insert(parent.clone()) {
            return false;
        }
        current = parent;
    }
    false
}

impl OutputDietStore {
    pub fn expand_ref<F>(
        &self,
        input: &ExpandRefInput<'_>,
        parent_of: F,
    ) -> Result<ExpandRefResult, ContextDietError>
    where
        F: FnMut(&ThreadId) -> Option<ThreadId>,
    {
        let normalized_id = input.ref_id.trim().strip_prefix('#').unwrap_or(input.ref_id.trim());
        let (owner_thread_id, snapshot_text, clamped) = {
            let inner = self.inner.lock();
            let Some(owner) = inner.ref_index.get(normalized_id).cloned() else {
                return Err(ContextDietError::UnresolvedRef {
                    reference: format!("#{normalized_id}"),
                });
            };
            let Some(snap) = inner
                .buckets
                .get(&owner)
                .and_then(|b| b.snapshots.get(normalized_id))
            else {
                return Err(ContextDietError::UnresolvedRef {
                    reference: format!("#{normalized_id}"),
                });
            };
            (owner, snap.text.clone(), snap.clamped)
        };

        if !can_read_owner_thread(&input.caller, &owner_thread_id, parent_of) {
            return Err(ContextDietError::AccessDenied {
                code: String::from("capability_denied"),
                message: format!(
                    "Caller is not authorized to expand #{normalized_id} owned by {owner_thread_id}."
                ),
            });
        }

        let lines: Vec<&str> = snapshot_text.split('\n').collect();
        let total_lines = lines.len().max(1);
        let start_line = input.start_line.unwrap_or(1).clamp(1, total_lines);
        let end_line = input
            .end_line
            .unwrap_or(total_lines)
            .clamp(start_line, total_lines);
        let max_chars = input
            .max_chars
            .unwrap_or(DEFAULT_EXPAND_MAX_CHARS)
            .clamp(MIN_EXPAND_MAX_CHARS, MAX_EXPAND_MAX_CHARS);

        let grep_query = input.grep.map(str::trim).filter(|g| !g.is_empty());
        let grep_regex = grep_query.and_then(|q| {
            RegexBuilder::new(q)
                .case_insensitive(true)
                .build()
                .ok()
        });
        let grep_lower = grep_query.map(str::to_ascii_lowercase);

        let mut rendered = String::new();
        let mut rendered_chars = 0usize;
        let mut truncated = false;
        let mut first_line = true;

        for line_no in start_line..=end_line {
            let line = lines.get(line_no - 1).copied().unwrap_or("");
            if let Some(re) = grep_regex.as_ref() {
                if !re.is_match(line) {
                    continue;
                }
            } else if let Some(needle) = grep_lower.as_ref()
                && !line.to_ascii_lowercase().contains(needle)
            {
                continue;
            }
            let formatted = format!("{line_no}: {line}");
            let sep_len = usize::from(!first_line);
            let formatted_chars = formatted.chars().count();
            if rendered_chars + sep_len + formatted_chars > max_chars {
                let remaining = max_chars.saturating_sub(rendered_chars + sep_len);
                if remaining > 0 {
                    if !first_line {
                        rendered.push('\n');
                    }
                    let slice: String = formatted.chars().take(remaining).collect();
                    rendered.push_str(&slice);
                }
                rendered.push_str("\n... [truncated]");
                truncated = true;
                break;
            }
            if !first_line {
                rendered.push('\n');
                rendered_chars += 1;
            }
            rendered.push_str(&formatted);
            rendered_chars += formatted_chars;
            first_line = false;
        }

        Ok(ExpandRefResult {
            ref_id: normalized_id.to_owned(),
            owner_thread_id,
            total_lines,
            start_line,
            end_line,
            text: rendered,
            truncated,
            clamped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_dedup_shrinking_below_threshold_skips_orphan_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let store = OutputDietStore::default();
        let tid = ThreadId::new("thread_no_orphan")?;
        let text = format!("\x1b[32m{}\x1b[0m", "same\n".repeat(40));
        let res = store.store_and_fold(&StoreAndFoldInput {
            thread_id: tid.clone(),
            text: &text,
            tool_name: Some("cmd"),
            command: None,
            exit_code: Some(0),
            workspace_root: None,
            threshold_chars: Some(200),
        });
        assert!(res.result.folded);
        assert!(res.ref_id.is_none());
        assert!(store.inner.lock().ref_index.is_empty());
        assert!(store.get_thread_savings(&tid).saved_chars > 0);
        Ok(())
    }
}
