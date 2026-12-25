//! @layer L0
//! @purpose Bounded least-recently-used cache backed by a dense slab
//! @invariants Head is least recent, tail is most recent, links are slab indices
//! @public-surface BoundedLru

#![forbid(unsafe_code)]

use std::{borrow::Borrow, collections::HashMap, hash::Hash};

#[derive(Debug, Clone)]
struct Node<K, V> {
    key: K,
    value: V,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Hash lookups and insertion are amortized O(1). Promotion only rewires adjacent slots.
#[derive(Debug, Clone)]
pub struct BoundedLru<K, V> {
    capacity: usize,
    map: HashMap<K, usize>,
    nodes: Vec<Node<K, V>>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl<K: Hash + Eq + Clone, V> BoundedLru<K, V> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            map: HashMap::new(),
            nodes: Vec::new(),
            head: None,
            tail: None,
        }
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.nodes.clear();
        self.head = None;
        self.tail = None;
    }

    pub fn peek<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let &slot = self.map.get(key)?;
        Some(&self.nodes[slot].value)
    }

    pub fn get<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let &slot = self.map.get(key)?;
        self.promote(slot);
        Some(&self.nodes[slot].value)
    }

    /// Returns only the evicted entry. A zero capacity immediately evicts the input.
    pub fn insert(&mut self, key: K, value: V) -> Option<(K, V)> {
        if self.capacity == 0 {
            return Some((key, value));
        }
        if let Some(&slot) = self.map.get(&key) {
            self.nodes[slot].value = value;
            self.promote(slot);
            return None;
        }
        let evicted = if self.len() == self.capacity {
            self.head.map(|slot| self.take(slot))
        } else {
            None
        };
        let slot = self.nodes.len();
        self.map.insert(key.clone(), slot);
        self.nodes.push(Node {
            key,
            value,
            prev: self.tail,
            next: None,
        });
        self.link(self.tail, Some(slot));
        self.tail = Some(slot);
        evicted
    }

    pub fn remove<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        let &slot = self.map.get(key)?;
        Some(self.take(slot).1)
    }

    fn link(&mut self, prev: Option<usize>, next: Option<usize>) {
        if let Some(i) = prev {
            self.nodes[i].next = next;
        } else {
            self.head = next;
        }
        if let Some(i) = next {
            self.nodes[i].prev = prev;
        } else {
            self.tail = prev;
        }
    }

    fn promote(&mut self, slot: usize) {
        if self.tail != Some(slot) {
            self.link(self.nodes[slot].prev, self.nodes[slot].next);
            self.link(self.tail, Some(slot));
            self.link(Some(slot), None);
        }
    }

    fn take(&mut self, slot: usize) -> (K, V) {
        self.link(self.nodes[slot].prev, self.nodes[slot].next);
        let removed = self.nodes.swap_remove(slot);
        self.map.remove(&removed.key);
        // Only the last slab node can move. Repair both links and its lookup slot.
        if let Some(moved) = self.nodes.get(slot) {
            let (prev, next) = (moved.prev, moved.next);
            if let Some(index) = self.map.get_mut(&moved.key) {
                *index = slot;
            }
            self.link(prev, Some(slot));
            self.link(Some(slot), next);
        }
        (removed.key, removed.value)
    }
}

#[cfg(test)]
mod tests;
