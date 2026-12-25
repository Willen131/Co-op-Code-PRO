//! @layer L3
//! @purpose Bounded O(1) slab LRU cache for small static assets (`<= 256 KiB`, `64` entries, `16 MiB` total)
//! @invariants Zero unwrap/expect/todo/dbg; keys validated by `(size, mtime_ns)` and serves zero-copy `Bytes`
//! @public-surface ASSET_CACHE_MAX_FILE_BYTES, AssetCache

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::body::Bytes;

pub(crate) const ASSET_CACHE_MAX_FILE_BYTES: usize = 256 * 1024;
const ASSET_CACHE_MAX_ENTRIES: usize = 64;
const ASSET_CACHE_MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
struct CachedAssetNode {
    key: PathBuf,
    size: u64,
    mtime_ns: u128,
    bytes: Bytes,
    prev: Option<usize>,
    next: Option<usize>,
}

#[derive(Debug, Default)]
pub(crate) struct AssetCache {
    map: HashMap<PathBuf, usize>,
    nodes: Vec<Option<CachedAssetNode>>,
    free: Vec<usize>,
    head: Option<usize>,
    tail: Option<usize>,
    total_bytes: usize,
}

impl AssetCache {
    fn unlink(&mut self, idx: usize) {
        let (prev, next) = match self.nodes.get(idx).and_then(Option::as_ref) {
            Some(n) => (n.prev, n.next),
            None => return,
        };
        if let Some(p) = prev {
            if let Some(Some(pn)) = self.nodes.get_mut(p) {
                pn.next = next;
            }
        } else {
            self.head = next;
        }
        if let Some(n) = next {
            if let Some(Some(nn)) = self.nodes.get_mut(n) {
                nn.prev = prev;
            }
        } else {
            self.tail = prev;
        }
        if let Some(Some(node)) = self.nodes.get_mut(idx) {
            node.prev = None;
            node.next = None;
        }
    }

    fn push_tail(&mut self, idx: usize) {
        let old_tail = self.tail;
        if let Some(Some(node)) = self.nodes.get_mut(idx) {
            node.prev = old_tail;
            node.next = None;
        }
        if let Some(t) = old_tail {
            if let Some(Some(tn)) = self.nodes.get_mut(t) {
                tn.next = Some(idx);
            }
        } else {
            self.head = Some(idx);
        }
        self.tail = Some(idx);
    }

    pub(crate) fn get(&mut self, path: &Path, size: u64, mtime_ns: u128) -> Option<Bytes> {
        let idx = *self.map.get(path)?;
        let matches = self
            .nodes
            .get(idx)
            .and_then(Option::as_ref)
            .is_some_and(|n| n.size == size && n.mtime_ns == mtime_ns);
        if !matches {
            self.remove_slot(idx);
            return None;
        }
        if self.tail != Some(idx) {
            self.unlink(idx);
            self.push_tail(idx);
        }
        self.nodes
            .get(idx)
            .and_then(Option::as_ref)
            .map(|n| n.bytes.clone())
    }

    fn remove_slot(&mut self, idx: usize) {
        self.unlink(idx);
        if let Some(node) = self.nodes.get_mut(idx).and_then(Option::take) {
            self.map.remove(&node.key);
            self.total_bytes = self.total_bytes.saturating_sub(node.bytes.len());
            self.free.push(idx);
        }
    }

    pub(crate) fn insert(&mut self, key: PathBuf, size: u64, mtime_ns: u128, bytes: Bytes) {
        let len = bytes.len();
        if len > ASSET_CACHE_MAX_FILE_BYTES || len > ASSET_CACHE_MAX_TOTAL_BYTES {
            return;
        }
        if let Some(&old_idx) = self.map.get(&key) {
            self.remove_slot(old_idx);
        }
        while self.map.len() >= ASSET_CACHE_MAX_ENTRIES
            || self.total_bytes.saturating_add(len) > ASSET_CACHE_MAX_TOTAL_BYTES
        {
            let Some(oldest) = self.head else { break };
            self.remove_slot(oldest);
        }
        let node = CachedAssetNode {
            key: key.clone(),
            size,
            mtime_ns,
            bytes,
            prev: None,
            next: None,
        };
        let idx = if let Some(slot) = self.free.pop() {
            self.nodes[slot] = Some(node);
            slot
        } else {
            self.nodes.push(Some(node));
            self.nodes.len() - 1
        };
        self.total_bytes = self.total_bytes.saturating_add(len);
        self.map.insert(key, idx);
        self.push_tail(idx);
    }
}
