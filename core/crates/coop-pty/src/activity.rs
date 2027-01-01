//! OSC 7501 status projection and feature detection.
//! https://gist.github.com/mitchellh/7acae3abd8355c1c00287d67e96c913a

use serde::Serialize;

const MAX_SEQUENCE: usize = 4096;
const MAX_RECORDS: usize = 256;
pub(crate) const PROBE: &[u8] = b"7501;?";

#[derive(Default)]
pub(crate) struct ActivityEvents {
    pub(crate) changed: bool,
    pub(crate) probes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalActivity {
    Running,
    Approval,
    Authentication,
    Input,
    Completed,
    Failed,
}

/// A state and its revision must be read under the same watch guard.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ActivityStatus {
    pub state: Option<TerminalActivity>,
    pub revision: u64,
}

#[derive(Default)]
enum Scan {
    #[default]
    Ground,
    Escape,
    Osc,
    OscEscape,
    OscIgnore,
    OscIgnoreEscape,
}

#[derive(Clone, Copy)]
struct RecordId {
    bytes: [u8; 128],
    len: usize,
}

impl RecordId {
    const EMPTY: Self = Self {
        bytes: [0; 128],
        len: 0,
    };

    fn new(id: &[u8]) -> Self {
        let mut key = Self::EMPTY;
        key.bytes[..id.len()].copy_from_slice(id);
        key.len = id.len();
        key
    }
}

impl AsRef<[u8]> for RecordId {
    fn as_ref(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

// The size bound applies even to arbitrary application output. Keep ids inline,
// including the anonymous root. No heap activity in the reader's scan path.
struct Records {
    entries: [(RecordId, TerminalActivity); MAX_RECORDS],
    used: usize,
}

impl Records {
    fn len(&self) -> usize {
        self.used
    }

    fn iter(&self) -> std::slice::Iter<'_, (RecordId, TerminalActivity)> {
        self.entries[..self.used].iter()
    }

    fn retain(&mut self, keep: impl Fn(&[u8], TerminalActivity) -> bool) {
        let mut out = 0;
        for index in 0..self.used {
            let (id, state) = &self.entries[index];
            if keep(id.as_ref(), *state) {
                if out != index {
                    self.entries[out] = self.entries[index];
                }
                out += 1;
            }
        }
        self.used = out;
    }

    fn push(&mut self, id: &[u8], value: TerminalActivity) {
        if self.len() == MAX_RECORDS {
            self.entries.copy_within(1.., 0);
            self.used -= 1;
        }
        self.entries[self.used] = (RecordId::new(id), value);
        self.used += 1;
    }
}

pub(crate) struct ActivityParser {
    scan: Scan,
    body: [u8; MAX_SEQUENCE],
    filled: usize,
    records: Records,
}

impl Default for ActivityParser {
    fn default() -> Self {
        Self {
            scan: Scan::Ground,
            body: [0; MAX_SEQUENCE],
            filled: 0,
            records: Records {
                entries: [(RecordId::EMPTY, TerminalActivity::Running); MAX_RECORDS],
                used: 0,
            },
        }
    }
}

impl ActivityParser {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> ActivityEvents {
        use Scan::{Escape, Ground, Osc, OscEscape, OscIgnore, OscIgnoreEscape};
        let mut events = ActivityEvents::default();
        if matches!(self.scan, Ground) && !bytes.contains(&0x1b) {
            return events;
        }
        for &byte in bytes {
            self.scan = match (&self.scan, byte) {
                (_, 0x18 | 0x1a) => Ground,
                // An oversized string owns everything up to its terminator,
                // including embedded reports, probes and full resets.
                (OscIgnore | OscIgnoreEscape, 7) | (OscIgnoreEscape, b'\\') => Ground,
                (OscIgnore | OscIgnoreEscape, 0x1b) => OscIgnoreEscape,
                (OscIgnore | OscIgnoreEscape, _) => OscIgnore,
                (Osc, 0x1b) if self.filled == MAX_SEQUENCE - 3 => OscIgnoreEscape,
                (Osc, 0x1b) => OscEscape,
                (_, 0x1b) => Escape,
                (Escape | OscEscape, b']') => {
                    self.filled = 0;
                    Osc
                }
                (Escape | OscEscape, b'c') => {
                    self.records.used = 0;
                    events.changed = true;
                    Ground
                }
                (Osc, 7) | (OscEscape, b'\\') => {
                    let framing = if byte == 7 { 3 } else { 4 };
                    if self.filled + framing <= MAX_SEQUENCE {
                        if &self.body[..self.filled] == PROBE {
                            events.probes += 1;
                        } else {
                            events.changed |= self.apply();
                        }
                    }
                    Ground
                }
                (Osc, _) if self.filled < MAX_SEQUENCE - 3 => {
                    self.body[self.filled] = byte;
                    self.filled += 1;
                    Osc
                }
                (Osc, _) => OscIgnore,
                _ => Ground,
            };
        }
        events
    }

    fn apply(&mut self) -> bool {
        let body = &self.body[..self.filled];
        if body == b"133;A" || body.starts_with(b"133;A;") {
            self.end_command();
            return true;
        }
        let Some((id, change)) = body.strip_prefix(b"7501;").and_then(parse_report) else {
            return false;
        };
        if matches!(change, Change::Clear) {
            self.records.retain(|key, _| {
                !id.is_empty()
                    && !key
                        .strip_prefix(id)
                        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(b"/"))
            });
            return true;
        }
        self.records.retain(|key, _| key != id);
        if let Change::Set(activity) = change {
            self.records.push(id, activity);
        }
        true
    }

    pub(crate) fn end_command(&mut self) {
        use TerminalActivity::{Completed, Failed};
        self.records.retain(|_, a| matches!(a, Completed | Failed));
    }

    pub(crate) fn current(&self) -> Option<TerminalActivity> {
        use TerminalActivity::*;
        // Prefer requests for attention, breaking ties by most recent update.
        self.records
            .iter()
            .map(|(_, state)| *state)
            .max_by_key(|a| match a {
                Approval | Authentication | Input => 3,
                Failed => 2,
                Running => 1,
                Completed => 0,
            })
    }
}

enum Change {
    Set(TerminalActivity),
    Idle,
    Clear,
}

fn valid_segment(value: &[u8]) -> bool {
    (1..=32).contains(&value.len())
        && value
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(b))
}

fn parse_report(body: &[u8]) -> Option<(&[u8], Change)> {
    use TerminalActivity::*;
    let mut state = &b""[..];
    let mut kind = &b""[..];
    let mut id = &b""[..];
    for pair in body.split(|&b| b == b':') {
        let Some(sep) = pair.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = pair[..sep].trim_ascii();
        let value = pair[sep + 1..].trim_ascii();
        if key.len() > 16 {
            return None;
        }
        if key.is_empty() || !key.iter().all(u8::is_ascii_lowercase) {
            continue;
        }
        // Validate constrained fields before skipping malformed pairs. Dropping
        // a bad id, for example, would turn a scoped clear into a global one.
        match key {
            b"id" => {
                if value.len() > 128
                    || !value
                        .split(|&b| b == b'/')
                        .enumerate()
                        .all(|(i, part)| i < 8 && valid_segment(part))
                {
                    return None;
                }
                id = value;
            }
            b"app" if !valid_segment(value) => return None,
            b"msg" if !valid_text(value, 2048) => return None,
            b"title" if !valid_text(value, 192) => return None,
            b"state" | b"kind"
                if !value
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(b)) =>
            {
                continue;
            }
            b"state" => state = value,
            b"kind" => kind = value,
            _ => {}
        }
    }
    let change = match state {
        b"clear" => Change::Clear,
        b"idle" => Change::Idle,
        b"working" => Change::Set(Running),
        b"blocked" => Change::Set(match kind {
            b"permission" => Approval,
            b"auth" => Authentication,
            _ => Input,
        }),
        b"done" => Change::Set(Completed),
        b"error" => Change::Set(Failed),
        _ => return None,
    };
    Some((id, change))
}

// Validate optional padded or unpadded base64 without retaining any free text.
fn valid_text(data: &[u8], limit: usize) -> bool {
    if data.len() > limit.div_ceil(3) * 4 {
        return false;
    }
    let end = data.iter().position(|&b| b == b'=').unwrap_or(data.len());
    if end != data.len() && (!data.len().is_multiple_of(4) || !matches!(&data[end..], b"=" | b"=="))
    {
        return false;
    }
    let mut decoded = [0u8; 2048];
    let mut size = 0;
    let mut bits = 0;
    let mut pending = 0u16;
    for &byte in &data[..end] {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return false,
        };
        pending = (pending << 6) | u16::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            if size >= limit {
                return false;
            }
            decoded[size] = (pending >> bits) as u8;
            size += 1;
            pending &= (1 << bits) - 1;
        }
    }
    bits < 6
        && pending == 0
        && std::str::from_utf8(&decoded[..size]).is_ok_and(|s| !s.chars().any(char::is_control))
}

#[cfg(test)]
#[path = "activity_tests.rs"]
mod tests;
