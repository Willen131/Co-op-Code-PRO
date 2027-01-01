//! Mode privilege lattices, outbox lane discriminants, event sequence, and run ordinal bounds
//! Zero I/O; lattice ordering matches Co-op Code permission escalation rules

use std::fmt;

use serde::{Deserialize, Serialize};

pub use crate::error::{CategorizedError, CoopErrorKind};

/// Ordered privilege lattice: `ApprovalRequired < AutoAcceptEdits < Auto < FullAccess`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeMode {
    #[default]
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

impl RuntimeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "approval-required",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::Auto => "auto",
            Self::FullAccess => "full-access",
        }
    }

    /// Lattice meet: returns the lower-privilege mode (ceiling clamp).
    pub const fn clamp_ceiling(self, ceiling: Self) -> Self {
        if (self as u8) <= (ceiling as u8) {
            self
        } else {
            ceiling
        }
    }

    /// Lattice join: returns the higher-privilege mode.
    pub const fn max_privilege(self, other: Self) -> Self {
        if (self as u8) >= (other as u8) {
            self
        } else {
            other
        }
    }
}

impl fmt::Display for RuntimeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Ordered interaction lattice: `Plan < Default`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InteractionMode {
    Plan,
    #[default]
    Default,
}

impl InteractionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Default => "default",
        }
    }
}

impl fmt::Display for InteractionMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Effect outbox scheduling lane with stable integer discriminants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum OutboxLane {
    #[default]
    Primary = 0,
    TitleGeneration = 1,
    Control = 2,
    Housekeeping = 3,
}

impl OutboxLane {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Primary),
            1 => Some(Self::TitleGeneration),
            2 => Some(Self::Control),
            3 => Some(Self::Housekeeping),
            _ => None,
        }
    }

    /// Lower ranks are claimed first, independently of the stable lane IDs.
    pub const fn claim_priority(self) -> u8 {
        match self {
            Self::Control => 0,
            Self::Primary => 1,
            Self::Housekeeping => 2,
            Self::TitleGeneration => 3,
        }
    }
}

/// Monotonic persisted orchestration event sequence number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventSequence(pub i64);

impl EventSequence {
    pub const fn as_i64(self) -> i64 {
        self.0
    }

    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(next) => Some(Self(next)),
            None => None,
        }
    }
}

impl fmt::Display for EventSequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Per-thread run ordinal owning a contiguous 1,000,000-slot band for turn items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunOrdinal(pub i64);

impl RunOrdinal {
    pub const TURN_ITEM_SLOT_STRIDE: i64 = 1_000_000;

    pub const fn as_i64(self) -> i64 {
        self.0
    }

    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(next) => Some(Self(next)),
            None => None,
        }
    }

    /// Returns inclusive turn-item slot bounds `[ordinal * 1_000_000, ordinal * 1_000_000 + 999_999]`.
    pub const fn turn_item_slot_bounds(self) -> (i64, i64) {
        let start = self.0.saturating_mul(Self::TURN_ITEM_SLOT_STRIDE);
        let end = start.saturating_add(Self::TURN_ITEM_SLOT_STRIDE - 1);
        (start, end)
    }
}

impl fmt::Display for RunOrdinal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_mode_lattice_ordering_and_wire_serde() -> Result<(), serde_json::Error> {
        let ordered = [
            (RuntimeMode::ApprovalRequired, "\"approval-required\""),
            (RuntimeMode::AutoAcceptEdits, "\"auto-accept-edits\""),
            (RuntimeMode::Auto, "\"auto\""),
            (RuntimeMode::FullAccess, "\"full-access\""),
        ];
        for pair in ordered.windows(2) {
            assert!(pair[0].0 < pair[1].0);
            assert_eq!(pair[1].0.clamp_ceiling(pair[0].0), pair[0].0);
            assert_eq!(pair[0].0.max_privilege(pair[1].0), pair[1].0);
        }
        for (mode, expected) in ordered {
            assert_eq!(serde_json::to_string(&mode)?, expected);
            let decoded: RuntimeMode = serde_json::from_str(expected)?;
            assert_eq!(decoded, mode);
        }
        Ok(())
    }

    #[test]
    fn interaction_mode_outbox_lane_and_ordinals() -> Result<(), serde_json::Error> {
        assert!(InteractionMode::Plan < InteractionMode::Default);
        assert_eq!(serde_json::to_string(&InteractionMode::Plan)?, "\"plan\"");
        assert_eq!(serde_json::to_string(&InteractionMode::Default)?, "\"default\"");
        assert_eq!(serde_json::from_str::<InteractionMode>("\"plan\"")?, InteractionMode::Plan);
        assert_eq!(
            serde_json::from_str::<InteractionMode>("\"default\"")?,
            InteractionMode::Default
        );

        for (lane, id) in [
            (OutboxLane::Primary, 0),
            (OutboxLane::TitleGeneration, 1),
            (OutboxLane::Control, 2),
            (OutboxLane::Housekeeping, 3),
        ] {
            assert_eq!(lane.as_u8(), id);
            assert_eq!(OutboxLane::from_u8(id), Some(lane));
        }
        assert_eq!(OutboxLane::from_u8(4), None);

        assert_eq!(EventSequence(9).next(), Some(EventSequence(10)));
        assert_eq!(EventSequence(i64::MAX).next(), None);
        assert_eq!(RunOrdinal(0).turn_item_slot_bounds(), (0, 999_999));
        assert_eq!(RunOrdinal(1).turn_item_slot_bounds(), (1_000_000, 1_999_999));
        assert_eq!(RunOrdinal(42).turn_item_slot_bounds(), (42_000_000, 42_999_999));
        Ok(())
    }
}
