use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::rpc_envelope::SOCKET_HEARTBEAT_FRAME;

pub const SOCKET_FRAME_PARTS_QUERY_PARAM: &str = "frameParts";
pub const SOCKET_FRAME_PART_BYTES: usize = 48 * 1024;
pub const SOCKET_FRAME_PART_PREFIX: char = '\u{001e}';

/// Effect v4 `Schema.Option(T)` JSON wire encoding (`{"_tag":"None"}` | `{"_tag":"Some","value":T}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum EffectOption<T> {
    None,
    Some { value: T },
}

impl<T> EffectOption<T> {
    pub fn is_some(&self) -> bool {
        matches!(self, Self::Some { .. })
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    pub fn as_ref(&self) -> Option<&T> {
        match self {
            Self::Some { value } => Some(value),
            Self::None => None,
        }
    }
}

impl<T> From<Option<T>> for EffectOption<T> {
    fn from(value: Option<T>) -> Self {
        match value {
            Some(v) => Self::Some { value: v },
            None => Self::None,
        }
    }
}

impl<T> From<EffectOption<T>> for Option<T> {
    fn from(value: EffectOption<T>) -> Self {
        match value {
            EffectOption::Some { value } => Some(value),
            EffectOption::None => None,
        }
    }
}

/// Drops array elements failing decode and legacy `null` holes (`baseSchemas.ts:98-138`).
pub fn deserialize_forward_compatible_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let raw = Vec::<Value>::deserialize(deserializer)?;
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        if item.is_null() {
            continue;
        }
        if let Ok(decoded) = serde_json::from_value::<T>(item) {
            out.push(decoded);
        }
    }
    Ok(out)
}

/// Splits a UTF-8 frame along char boundaries so non-final parts carry `\u{001e}` prefix.
pub fn split_socket_frame_parts(frame: &str, max_bytes: usize) -> Vec<String> {
    socket_frame_parts(frame, max_bytes).collect()
}

/// Build only the part currently being sent, even for multi-megabyte responses.
pub fn socket_frame_parts(mut frame: &str, max_bytes: usize) -> impl Iterator<Item = String> {
    let prefix_len = SOCKET_FRAME_PART_PREFIX.len_utf8();
    let budget = if frame.len() <= max_bytes {
        max_bytes
    } else {
        max_bytes.saturating_sub(prefix_len)
    };
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let split = frame.floor_char_boundary(budget).max(frame.ceil_char_boundary(1));
        if split == frame.len() {
            done = true;
            return Some(frame.to_owned());
        }
        let mut part = String::with_capacity(prefix_len + split);
        part.push(SOCKET_FRAME_PART_PREFIX);
        part.push_str(&frame[..split]);
        frame = &frame[split..];
        Some(part)
    })
}

/// Reassembles `\u{001e}`-prefixed frame parts, returning synthetic Pong while buffering.
#[derive(Debug, Default)]
pub struct FramePartJoiner {
    pending: String,
}

impl FramePartJoiner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn push(&mut self, frame: &str) -> String {
        if let Some(rest) = frame.strip_prefix(SOCKET_FRAME_PART_PREFIX) {
            self.pending.push_str(rest);
            return SOCKET_HEARTBEAT_FRAME.to_owned();
        }
        if self.pending.is_empty() {
            return frame.to_owned();
        }
        self.pending.push_str(frame);
        std::mem::take(&mut self.pending)
    }
}
