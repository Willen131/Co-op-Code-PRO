use super::{ACTIVE_CHUNK_BYTES, CommandOutputFrameKind, Frame};
use std::{collections::VecDeque, sync::Arc};

#[derive(Debug, Clone)]
struct TailChunk {
    text: Arc<str>,
    offset: usize,
    newlines: usize,
}

impl TailChunk {
    fn as_str(&self) -> &str {
        &self.text[self.offset..]
    }
    fn len(&self) -> usize {
        self.text.len() - self.offset
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct TailBuffer {
    chunks: VecDeque<TailChunk>,
    active: String,
    active_newlines: usize,
    total_bytes: usize,
    total_newlines: usize,
    cached_snapshot: Option<Arc<str>>,
    pub(super) truncated: bool,
    pub(super) running: bool,
}

impl TailBuffer {
    pub(super) fn new() -> Self {
        Self {
            running: true,
            ..Self::default()
        }
    }
    pub(super) fn is_empty(&self) -> bool {
        self.total_bytes == 0
    }

    fn seal_active(&mut self) {
        if self.active.is_empty() {
            return;
        }
        let (text, newlines) = (
            std::mem::take(&mut self.active),
            std::mem::take(&mut self.active_newlines),
        );
        self.chunks.push_back(TailChunk {
            text: Arc::from(text),
            offset: 0,
            newlines,
        });
    }

    pub(super) fn append(&mut self, delta: &str, max_bytes: usize, shared: Option<&Arc<str>>) {
        self.cached_snapshot = None;
        if delta.len() > max_bytes {
            let kept = &delta[trim_tail_to_newline_boundary(delta, max_bytes)..];
            self.chunks.clear();
            self.chunks.shrink_to_fit();
            self.active.clear();
            self.active.shrink_to_fit();
            self.active_newlines = 0;
            self.total_bytes = kept.len();
            self.total_newlines = count_newlines(kept);
            self.truncated = true;
            if !kept.is_empty() {
                self.chunks.push_back(TailChunk {
                    text: Arc::from(kept),
                    offset: 0,
                    newlines: self.total_newlines,
                });
            }
            return;
        }
        let nl = count_newlines(delta);
        if delta.len() > ACTIVE_CHUNK_BYTES {
            self.seal_active();
            let text = shared.map_or_else(|| Arc::from(delta), Arc::clone);
            self.chunks.push_back(TailChunk {
                text,
                offset: 0,
                newlines: nl,
            });
        } else {
            self.active.push_str(delta);
            self.active_newlines += nl;
            if self.active.len() >= ACTIVE_CHUNK_BYTES {
                self.seal_active();
            }
        }
        self.total_bytes += delta.len();
        self.total_newlines += nl;
        if self.total_bytes > max_bytes {
            self.trim_to_max_bytes(max_bytes);
        }
    }

    fn pop_front_chunk(&mut self) -> Option<TailChunk> {
        let dropped = self.chunks.pop_front()?;
        self.total_bytes -= dropped.len();
        self.total_newlines -= dropped.newlines;
        Some(dropped)
    }

    fn trim_to_max_bytes(&mut self, max_bytes: usize) {
        self.seal_active();
        self.truncated = true;
        let mut excess = self.total_bytes.saturating_sub(max_bytes);
        while excess > 0 && self.chunks.front().is_some_and(|c| c.len() <= excess) {
            if let Some(d) = self.pop_front_chunk() {
                excess -= d.len();
            }
        }
        let mut head_cut = excess;
        if let Some(front) = self.chunks.front() {
            let s = front.as_str();
            while head_cut < s.len() && !s.is_char_boundary(head_cut) {
                head_cut += 1;
            }
        }
        if self.total_newlines > 0
            && let Some((chunk_idx, nl_end)) = self.find_newline_cut(head_cut)
        {
            for _ in 0..chunk_idx {
                self.pop_front_chunk();
            }
            self.drop_front_bytes(nl_end);
            return;
        }
        self.drop_front_bytes(head_cut);
    }

    fn find_newline_cut(&self, head_cut: usize) -> Option<(usize, usize)> {
        let mut remaining = self.total_bytes;
        for (idx, chunk) in self.chunks.iter().enumerate() {
            let s = chunk.as_str();
            remaining -= s.len();
            let start = if idx == 0 { head_cut } else { 0 };
            if start < s.len()
                && let Some(rel) = s[start..].find('\n')
            {
                let nl_end = start + rel + 1;
                return (nl_end < s.len() || remaining > 0).then_some((idx, nl_end));
            }
        }
        None
    }

    fn drop_front_bytes(&mut self, count: usize) {
        if count == 0 {
            return;
        }
        if self.chunks.front().is_some_and(|f| count >= f.len()) {
            self.pop_front_chunk();
            return;
        }
        let Some(front) = self.chunks.front_mut() else {
            return;
        };
        let dropped_nl = count_newlines(&front.text[front.offset..front.offset + count]);
        front.offset += count;
        front.newlines -= dropped_nl;
        self.total_bytes -= count;
        self.total_newlines -= dropped_nl;
        if front.offset * 2 >= front.text.len() {
            front.text = Arc::from(&front.text[front.offset..]);
            front.offset = 0;
        }
    }

    fn snapshot_arc(&mut self) -> Arc<str> {
        if let Some(cached) = &self.cached_snapshot {
            return Arc::clone(cached);
        }
        let built: Arc<str> = if self.chunks.is_empty() {
            Arc::from(self.active.as_str())
        } else if self.chunks.len() == 1 && self.active.is_empty() {
            let f = &self.chunks[0];
            if f.offset == 0 {
                Arc::clone(&f.text)
            } else {
                Arc::from(f.as_str())
            }
        } else {
            let mut out = String::with_capacity(self.total_bytes);
            for chunk in &self.chunks {
                out.push_str(chunk.as_str());
            }
            out.push_str(&self.active);
            Arc::from(out)
        };
        self.cached_snapshot = Some(Arc::clone(&built));
        built
    }

    pub(super) fn snapshot_frame(&mut self) -> Frame {
        Frame {
            kind: CommandOutputFrameKind::Replace,
            text: self.snapshot_arc(),
            truncated: self.truncated,
            running: self.running,
        }
    }
}

impl TailBuffer {
    pub(super) fn suffix<'a>(&self, mut output: &'a str) -> Option<&'a str> {
        for chunk in &self.chunks {
            output = output.strip_prefix(chunk.as_str())?;
        }
        output.strip_prefix(self.active.as_str())
    }
}

fn count_newlines(text: &str) -> usize {
    text.as_bytes().iter().filter(|&&b| b == b'\n').count()
}

fn trim_tail_to_newline_boundary(text: &str, max_bytes: usize) -> usize {
    let mut start = text.len().saturating_sub(max_bytes);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    if let Some(rel_nl) = text[start..].find('\n') {
        let candidate = start + rel_nl + 1;
        if candidate < text.len() {
            return candidate;
        }
    }
    start
}
