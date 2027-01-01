//! Incremental command output. Keep the first preview and a bounded rolling suffix.
use super::PREVIEW;
use std::collections::VecDeque;

const CAPACITY: usize = 4 * 1024 * 1024 + PREVIEW;

#[derive(Default)]
pub(super) struct Tail {
    bytes: VecDeque<u8>,
    // Prefix length, rounded down to a UTF-8 boundary on the first eviction.
    head: Option<usize>,
    read: usize,
}

// Only an incomplete final codepoint should wait for the next pipe read.
// Invalid sequences elsewhere are decoded lossily, as for completed output.
fn pending(bytes: &[u8]) -> usize {
    let suffix = &bytes[bytes.len().saturating_sub(3)..];
    let Some(start) = suffix.iter().rposition(|b| !matches!(b, 0x80..=0xbf)) else {
        return 0;
    };
    let last = &suffix[start..];
    if std::str::from_utf8(last).is_err_and(|e| e.error_len().is_none()) {
        last.len()
    } else {
        0
    }
}

impl Tail {
    pub(super) fn append(&mut self, bytes: &[u8]) {
        let (fill, extra) = bytes.split_at(bytes.len().min(CAPACITY - self.bytes.len()));
        self.bytes.extend(fill);
        if extra.is_empty() {
            return;
        }

        let head = *self.head.get_or_insert_with(|| {
            let prefix = &self.bytes.make_contiguous()[..PREVIEW];
            PREVIEW - pending(prefix)
        });
        let discard = extra.len().min(self.bytes.len() - head);
        self.bytes.drain(head..head + discard);
        self.bytes.extend(&extra[extra.len() - discard..]);

        // A cut can strand up to three continuation bytes at the new seam.
        let skip = self
            .bytes
            .range(head..)
            .take(3)
            .take_while(|b| matches!(b, 0x80..=0xbf))
            .count();
        self.bytes.drain(head..head + skip);
        if self.read > head {
            self.read = self.read.saturating_sub(discard + skip).max(head);
        }
    }

    fn readable(&mut self, finished: bool) -> &[u8] {
        let bytes = self.bytes.make_contiguous();
        if finished {
            bytes
        } else {
            &bytes[..bytes.len() - pending(bytes)]
        }
    }

    pub(super) fn has_unread(&mut self) -> bool {
        let unread = self.bytes.len() - self.read;
        unread > 3 || (unread != 0 && self.read < self.readable(false).len())
    }

    pub(super) fn display(&mut self, finished: bool) -> String {
        let bytes = self.readable(finished);
        let mut start = bytes.len().saturating_sub(12 * 1024);
        if start > 0 {
            while start < bytes.len() && matches!(bytes[start], 0x80..=0xbf) {
                start += 1;
            }
        }
        String::from_utf8_lossy(&bytes[start..]).into_owned()
    }

    pub(super) fn take(&mut self, finished: bool, raw: &mut String) -> String {
        let start = self.read;
        let bytes = self.readable(finished);
        let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
        raw.push_str(&String::from_utf8_lossy(bytes));
        self.read = bytes.len();
        if finished {
            *self = Self::default();
        }
        text
    }
}
