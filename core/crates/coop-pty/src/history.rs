//! Bounded terminal scrollback history and VT query sanitizer.

use std::collections::VecDeque;

use bytes::{Buf, Bytes, BytesMut};

/// Default maximum retained lines in scrollback history (`Manager.ts:100`).
pub const DEFAULT_HISTORY_LINE_LIMIT: usize = 5_000;
/// Default maximum retained UTF-8 bytes in scrollback history (`Manager.ts:101`).
pub const DEFAULT_HISTORY_BYTE_LIMIT: usize = 8 * 1024 * 1024;
/// Maximum internal chunk size (`Manager.ts:104`).
pub const MAX_HISTORY_CHUNK_BYTES: usize = 16 * 1024;

#[path = "history_vt.rs"]
mod history_vt;
pub use self::history_vt::{VtHistorySanitizer, sanitize_vt_history_chunk};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeqState {
    Ground,
    Esc,
    Csi,
    Osc,
    StringSeq,
    StringEsc,
}

fn seq_state_after(mut state: SeqState, data: &[u8]) -> SeqState {
    for &byte in data {
        state = match state {
            SeqState::Ground => if byte == 0x1b { SeqState::Esc } else { SeqState::Ground },
            SeqState::Esc => match byte {
                b'[' => SeqState::Csi,
                b']' => SeqState::Osc,
                b'P' | b'^' | b'_' | b'X' => SeqState::StringSeq,
                0x20..=0x2f => SeqState::Esc,
                0x1b => SeqState::Esc,
                _ => SeqState::Ground,
            },
            SeqState::Csi => match byte {
                0x18 | 0x1a | 0x40..=0x7e => SeqState::Ground,
                0x1b => SeqState::Esc,
                _ => SeqState::Csi,
            },
            SeqState::Osc => match byte {
                0x07 | 0x18 | 0x1a => SeqState::Ground,
                0x1b => SeqState::StringEsc,
                _ => SeqState::Osc,
            },
            SeqState::StringSeq => match byte {
                0x18 | 0x1a => SeqState::Ground,
                0x1b => SeqState::StringEsc,
                _ => SeqState::StringSeq,
            },
            SeqState::StringEsc => if byte == b'\\' { SeqState::Ground } else { SeqState::Esc },
        };
    }
    state
}

fn seq_end_offset(mut state: SeqState, data: &[u8]) -> usize {
    for (idx, &byte) in data.iter().enumerate() {
        state = seq_state_after(state, &[byte]);
        if state == SeqState::Ground {
            return idx + 1;
        }
    }
    data.len()
}

struct HistoryChunk {
    data: Bytes,
    line_breaks: usize,
}

/// Bounded terminal scrollback capped at `max_lines` and `max_bytes` in 16 KiB chunks.
pub struct BoundedTerminalHistory {
    max_lines: usize,
    max_bytes: usize,
    chunks: VecDeque<HistoryChunk>,
    active_tail: BytesMut,
    active_line_breaks: usize,
    total_bytes: usize,
    line_breaks: usize,
    last_byte: Option<u8>,
    seq_state: SeqState,
}

impl Default for BoundedTerminalHistory {
    fn default() -> Self {
        Self::new(DEFAULT_HISTORY_LINE_LIMIT, DEFAULT_HISTORY_BYTE_LIMIT)
    }
}

impl BoundedTerminalHistory {
    pub fn new(max_lines: usize, max_bytes: usize) -> Self {
        Self {
            max_lines,
            max_bytes,
            chunks: VecDeque::new(),
            active_tail: BytesMut::new(),
            active_line_breaks: 0,
            total_bytes: 0,
            line_breaks: 0,
            last_byte: None,
            seq_state: SeqState::Ground,
        }
    }

    pub fn byte_len(&self) -> usize {
        self.total_bytes
    }

    pub fn line_count(&self) -> usize {
        if self.total_bytes == 0 {
            0
        } else {
            self.line_breaks + usize::from(self.last_byte != Some(b'\n'))
        }
    }

    pub fn chunk_count(&self) -> usize {
        self.chunks.len() + usize::from(!self.active_tail.is_empty())
    }

    pub fn is_empty(&self) -> bool {
        self.total_bytes == 0
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
        self.chunks.shrink_to_fit();
        self.active_tail = BytesMut::new();
        self.active_line_breaks = 0;
        self.total_bytes = 0;
        self.line_breaks = 0;
        self.last_byte = None;
        self.seq_state = SeqState::Ground;
    }

    pub fn shrink_to_fit(&mut self) {
        self.chunks.shrink_to_fit();
        if self.active_tail.is_empty() {
            self.active_tail = BytesMut::new();
        }
    }

    pub fn append(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if self.max_lines == 0 || self.max_bytes == 0 {
            self.clear();
            return;
        }
        let mut offset = 0usize;
        while offset < data.len() {
            let mut end = (offset + MAX_HISTORY_CHUNK_BYTES).min(data.len());
            if end < data.len() {
                while end > offset && (data[end] & 0xc0) == 0x80 {
                    end -= 1;
                }
                if end == offset {
                    end = (offset + MAX_HISTORY_CHUNK_BYTES).min(data.len());
                }
            }
            self.push_chunk(&data[offset..end]);
            self.trim();
            offset = end;
        }
    }

    pub fn snapshot_chunks(&self) -> Vec<Bytes> {
        let mut out = Vec::with_capacity(self.chunk_count());
        for chunk in &self.chunks {
            out.push(chunk.data.clone());
        }
        if !self.active_tail.is_empty() {
            out.push(Bytes::copy_from_slice(&self.active_tail));
        }
        out
    }

    pub fn snapshot_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.total_bytes);
        for chunk in &self.chunks {
            out.extend_from_slice(&chunk.data);
        }
        if !self.active_tail.is_empty() {
            out.extend_from_slice(&self.active_tail);
        }
        out
    }

    pub fn snapshot_lossy_string(&self) -> String {
        String::from_utf8_lossy(&self.snapshot_bytes()).into_owned()
    }
}

impl BoundedTerminalHistory {
    fn flush_active_tail(&mut self) {
        if self.active_tail.is_empty() {
            return;
        }
        let data = self.active_tail.split().freeze();
        let line_breaks = std::mem::take(&mut self.active_line_breaks);
        self.chunks.push_back(HistoryChunk { data, line_breaks });
    }

    fn push_chunk(&mut self, slice: &[u8]) {
        if slice.is_empty() {
            return;
        }
        let breaks = slice.iter().filter(|&&b| b == b'\n').count();
        let tail_cap = self.max_bytes.min(MAX_HISTORY_CHUNK_BYTES);
        if !self.active_tail.is_empty()
            && self.active_tail.len().saturating_add(slice.len()) > tail_cap
        {
            self.flush_active_tail();
        }
        if self.active_tail.is_empty() && slice.len() >= tail_cap {
            self.chunks.push_back(HistoryChunk {
                data: Bytes::copy_from_slice(slice),
                line_breaks: breaks,
            });
        } else {
            if self.active_tail.capacity() < tail_cap {
                let additional = tail_cap.saturating_sub(self.active_tail.len());
                self.active_tail.reserve(additional);
            }
            self.active_tail.extend_from_slice(slice);
            self.active_line_breaks += breaks;
            if self.active_tail.len() >= tail_cap {
                self.flush_active_tail();
            }
        }
        self.total_bytes += slice.len();
        self.line_breaks += breaks;
        self.last_byte = slice.last().copied();
    }

    fn front_slice_and_breaks(&self) -> Option<(&[u8], usize)> {
        if let Some(front) = self.chunks.front() {
            Some((front.data.as_ref(), front.line_breaks))
        } else if !self.active_tail.is_empty() {
            Some((self.active_tail.as_ref(), self.active_line_breaks))
        } else {
            None
        }
    }

    fn discard_front(&mut self) {
        if let Some(front) = self.chunks.pop_front() {
            self.seq_state = seq_state_after(self.seq_state, &front.data);
            self.total_bytes = self.total_bytes.saturating_sub(front.data.len());
            self.line_breaks = self.line_breaks.saturating_sub(front.line_breaks);
            if self.chunks.is_empty() && self.active_tail.is_empty() {
                self.last_byte = None;
            }
        } else if !self.active_tail.is_empty() {
            self.seq_state = seq_state_after(self.seq_state, &self.active_tail);
            self.total_bytes = self.total_bytes.saturating_sub(self.active_tail.len());
            self.line_breaks = self.line_breaks.saturating_sub(self.active_line_breaks);
            self.active_tail.clear();
            self.active_line_breaks = 0;
            self.last_byte = None;
        }
    }

    fn trim_front(&mut self, offset: usize) {
        if offset == 0 {
            return;
        }
        if let Some(front) = self.chunks.front_mut() {
            if offset >= front.data.len() {
                self.discard_front();
                return;
            }
            let dropped = &front.data[..offset];
            let dropped_breaks = dropped.iter().filter(|&&b| b == b'\n').count();
            self.seq_state = seq_state_after(self.seq_state, dropped);
            front.data = front.data.slice(offset..);
            front.line_breaks = front.line_breaks.saturating_sub(dropped_breaks);
            self.total_bytes = self.total_bytes.saturating_sub(offset);
            self.line_breaks = self.line_breaks.saturating_sub(dropped_breaks);
            return;
        }
        if self.active_tail.is_empty() {
            return;
        }
        if offset >= self.active_tail.len() {
            self.discard_front();
            return;
        }
        let dropped = &self.active_tail[..offset];
        let dropped_breaks = dropped.iter().filter(|&&b| b == b'\n').count();
        self.seq_state = seq_state_after(self.seq_state, dropped);
        self.active_tail.advance(offset);
        self.active_line_breaks = self.active_line_breaks.saturating_sub(dropped_breaks);
        self.total_bytes = self.total_bytes.saturating_sub(offset);
        self.line_breaks = self.line_breaks.saturating_sub(dropped_breaks);
    }

    fn trim(&mut self) {
        let mut lines_to_drop = self.line_count().saturating_sub(self.max_lines);
        while lines_to_drop > 0 {
            let Some((front, front_breaks)) = self.front_slice_and_breaks() else {
                break;
            };
            if front_breaks < lines_to_drop {
                lines_to_drop -= front_breaks;
                self.discard_front();
                continue;
            }
            let mut offset = 0usize;
            for _ in 0..lines_to_drop {
                if let Some(pos) = front[offset..].iter().position(|&b| b == b'\n') {
                    offset += pos + 1;
                } else {
                    offset = front.len();
                    break;
                }
            }
            self.trim_front(offset);
            lines_to_drop = 0;
        }

        while self.total_bytes > self.max_bytes {
            let Some((front, _)) = self.front_slice_and_breaks() else {
                break;
            };
            let to_drop = self.total_bytes - self.max_bytes;
            if front.len() <= to_drop {
                self.discard_front();
                continue;
            }
            let mut offset = to_drop;
            while offset < front.len() && (front[offset] & 0xc0) == 0x80 {
                offset += 1;
            }
            self.trim_front(offset);
        }

        while self.seq_state != SeqState::Ground && !self.is_empty() {
            let Some((front, _)) = self.front_slice_and_breaks() else {
                break;
            };
            let drop_len = seq_end_offset(self.seq_state, front);
            self.trim_front(drop_len);
        }
    }
}

#[cfg(test)]
mod tail_tests {
    use super::*;

    #[test]
    fn active_tail_appends_in_place_without_reallocation_and_shrinks_on_clear() {
        let mut history = BoundedTerminalHistory::new(100_000, DEFAULT_HISTORY_BYTE_LIMIT);
        let total = MAX_HISTORY_CHUNK_BYTES * 3 + 17;
        let mut expected = Vec::with_capacity(total);
        let mut chunk_start_ptr: Option<*const u8> = None;
        let mut reallocs_within_chunk = 0usize;

        for i in 0..total {
            let byte = b'a' + (i % 26) as u8;
            expected.push(byte);
            history.append(&[byte]);
            let pos_in_chunk = (i + 1) % MAX_HISTORY_CHUNK_BYTES;
            if pos_in_chunk == 1 {
                chunk_start_ptr = Some(history.active_tail.as_ptr());
            } else if pos_in_chunk != 0
                && chunk_start_ptr != Some(history.active_tail.as_ptr())
            {
                reallocs_within_chunk += 1;
            }
        }

        assert_eq!(reallocs_within_chunk, 0);
        assert_eq!(history.byte_len(), total);
        assert_eq!(history.chunk_count(), 4);
        assert_eq!(history.snapshot_bytes(), expected);

        let snap1 = history.snapshot_chunks();
        let snap2 = history.snapshot_chunks();
        assert_eq!(snap1.len(), 4);
        for i in 0..3 {
            assert_eq!(snap1[i].as_ptr(), snap2[i].as_ptr());
        }

        history.clear();
        assert!(history.is_empty());
        assert_eq!(history.byte_len(), 0);
        assert_eq!(history.line_count(), 0);
        assert_eq!(history.chunk_count(), 0);
        assert_eq!(history.active_tail.capacity(), 0);
        assert_eq!(history.chunks.capacity(), 0);
    }

    #[test]
    fn active_tail_enforces_line_byte_utf8_and_escape_caps_without_flushed_chunks() {
        let mut by_lines = BoundedTerminalHistory::new(2, 4_096);
        by_lines.append(b"a\nb\nc\n");
        assert_eq!(by_lines.chunks.len(), 0);
        assert_eq!(by_lines.line_count(), 2);
        assert_eq!(by_lines.snapshot_bytes(), b"b\nc\n");

        let mut by_bytes = BoundedTerminalHistory::new(100, 10);
        by_bytes.append("abéééé".as_bytes());
        assert!(by_bytes.byte_len() <= 10);
        assert!(std::str::from_utf8(&by_bytes.snapshot_bytes()).is_ok());

        let mut flushed = BoundedTerminalHistory::new(100, 32);
        flushed.append(&[b'x'; 20]);
        flushed.append(&[b'y'; 20]);
        assert_eq!(flushed.byte_len(), 32);
        let mut expected = vec![b'x'; 12];
        expected.extend_from_slice(&[b'y'; 20]);
        assert_eq!(flushed.snapshot_bytes(), expected);

        let mut esc = BoundedTerminalHistory::new(100, 8);
        esc.append(b"\x1b[31mXYZ");
        assert!(esc.byte_len() <= 8);
        esc.append(b"123456");
        assert!(esc.byte_len() <= 8);
        assert_eq!(esc.seq_state, SeqState::Ground);
    }
}
