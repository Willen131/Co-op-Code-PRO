//! Run-partitioned 1,000,000-slot TurnItemPositionAllocator with pending steer preservation
//! Zero I/O; range = [runOrdinal * 1_000_000, +999_999]; pending items keep existing ordinal

use std::collections::{BTreeSet, HashMap, VecDeque};

use coop_primitives::RunOrdinal;

pub const POSITION_CACHE_MAX: usize = 8_192;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PositionPlacement {
    #[default]
    Append,
    RunStart,
}

#[derive(Debug, Clone)]
pub struct TurnItemPositionAllocator {
    positions: HashMap<String, i64>,
    band_ordinals: HashMap<i64, BTreeSet<i64>>,
    // Multiple items can clamp to the same upper bound.
    extra_occupants: HashMap<i64, usize>,
    position_order: VecDeque<String>,
    position_cache_max: usize,
}

impl Default for TurnItemPositionAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnItemPositionAllocator {
    pub fn new() -> Self {
        Self::with_capacity(POSITION_CACHE_MAX)
    }

    pub fn with_capacity(position_cache_max: usize) -> Self {
        Self {
            positions: HashMap::new(),
            band_ordinals: HashMap::new(),
            extra_occupants: HashMap::new(),
            position_order: VecDeque::new(),
            position_cache_max: position_cache_max.max(1),
        }
    }

    pub fn get(&self, item_id: &str) -> Option<i64> {
        self.positions.get(item_id).copied()
    }

    /// Normalizes or allocates an ordinal inside `[lower, upper]` for `item_id`.
    /// When `keep_existing` is true (pending steers), preserves an existing ordinal
    /// even if outside the incoming run range; once non-pending under a new run whose
    /// band does not contain the old ordinal, relocates into the new run's band.
    pub fn normalize(
        &mut self,
        item_id: &str,
        run_ordinal: Option<RunOrdinal>,
        placement: PositionPlacement,
        keep_existing: bool,
    ) -> i64 {
        let (lower, upper) = run_ordinal.unwrap_or(RunOrdinal(0)).turn_item_slot_bounds();

        if let Some(&existing) = self.positions.get(item_id)
            && (keep_existing || (existing >= lower && existing <= upper))
        {
            return existing;
        }

        // A relocation only reaches here when the old slot is outside the new bounds.
        // Saturating multiplication at i64::MIN can span two Euclidean bands.
        let mut start_taken = false;
        let mut last = lower;
        for band in Self::band(lower)..=Self::band(upper) {
            if let Some(slots) = self.band_ordinals.get(&band) {
                if placement == PositionPlacement::RunStart && slots.contains(&lower) {
                    start_taken = true;
                }
                if let Some(&max) = slots.range(lower..=upper).next_back() {
                    last = max;
                }
            }
        }
        let allocated = if placement == PositionPlacement::RunStart && !start_taken {
            lower
        } else {
            last.saturating_add(1).min(upper)
        };

        self.insert_position(item_id.to_owned(), allocated);
        allocated
    }

    fn band(ordinal: i64) -> i64 {
        ordinal.div_euclid(RunOrdinal::TURN_ITEM_SLOT_STRIDE)
    }

    fn release(&mut self, ordinal: i64) {
        if let Some(extra) = self.extra_occupants.get_mut(&ordinal) {
            *extra -= 1;
            if *extra == 0 {
                self.extra_occupants.remove(&ordinal);
            }
            return;
        }
        let band = Self::band(ordinal);
        if let Some(slots) = self.band_ordinals.get_mut(&band) {
            slots.remove(&ordinal);
            if slots.is_empty() {
                self.band_ordinals.remove(&band);
            }
        }
    }

    fn insert_position(&mut self, item_id: String, ordinal: i64) {
        if !self.positions.contains_key(&item_id) {
            if self.positions.len() >= self.position_cache_max
                && let Some(evicted) = self.position_order.pop_front()
                && let Some(old) = self.positions.remove(&evicted)
            {
                self.release(old);
            }
            self.position_order.push_back(item_id.clone());
        }
        if let Some(old) = self.positions.insert(item_id, ordinal) {
            self.release(old);
        }
        if !self
            .band_ordinals
            .entry(Self::band(ordinal))
            .or_default()
            .insert(ordinal)
        {
            *self.extra_occupants.entry(ordinal).or_default() += 1;
        }
    }
}
