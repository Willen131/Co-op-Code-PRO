//! VT escape sequence sanitizer for terminal history replay.

/// Strips dangerous replay sequences (DA1/DA2, DSR, DECRQM, XTVERSION, Kitty `?u`,
/// DECRQSS/XTGETTCAP, OSC 10/11/12 colors, OSC 52 clipboard, OSC 7501 probes, ESC Z)
/// so scrollback replay on `libghostty-vt` never triggers ghost input responses.
pub fn sanitize_vt_history_chunk(raw: &[u8]) -> Vec<u8> {
    let mut sanitizer = VtHistorySanitizer::new();
    sanitizer.push(raw)
}

/// Stateful chunk-by-chunk VT history sanitizer that buffers incomplete sequences.
#[derive(Debug, Default, Clone)]
pub struct VtHistorySanitizer {
    pending: Vec<u8>,
}

impl VtHistorySanitizer {
    pub fn new() -> Self {
        Self { pending: Vec::new() }
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn clear(&mut self) {
        self.pending.clear();
    }

    fn buffer_partial(&mut self, prefix: &[u8], tail: &[u8]) {
        const MAX_PENDING: usize = 16 * 1024;
        if prefix.len().saturating_add(tail.len()) <= MAX_PENDING {
            self.pending.extend_from_slice(prefix);
            self.pending.extend_from_slice(tail);
        }
    }

    /// Consumes a raw chunk and returns the sanitized bytes safe for scrollback.
    pub fn push(&mut self, raw: &[u8]) -> Vec<u8> {
        if self.pending.is_empty() && !raw.contains(&0x1b) {
            return raw.to_vec();
        }
        let mut input = std::mem::take(&mut self.pending);
        let pending_scan_start = input.len().saturating_sub(1);
        input.extend_from_slice(raw);

        let mut out = Vec::with_capacity(input.len());
        let mut index = 0usize;
        let mut c1_introducer: &'static [u8] = &[];

        while index < input.len() {
            if !c1_introducer.is_empty() || input[index] == 0x1b {
                let prefix = c1_introducer;
                c1_introducer = &[];
                let content_start = if !prefix.is_empty() { index } else { index + 2 };
                let next_byte = if !prefix.is_empty() {
                    prefix.get(1).copied()
                } else {
                    input.get(index + 1).copied()
                };
                let Some(next) = next_byte else {
                    self.buffer_partial(&[], &input[index..]);
                    return out;
                };

                match next {
                    b'[' => match scan_csi(&input, index, content_start, prefix, &mut out) {
                        ScanStep::Advance { next_index, c1 } => {
                            index = next_index;
                            c1_introducer = c1;
                        }
                        ScanStep::NeedMore => {
                            self.buffer_partial(prefix, &input[index..]);
                            return out;
                        }
                    },
                    b']' | b'P' | b'^' | b'_' => {
                        let scan_from = content_start.max(pending_scan_start);
                        match scan_string(&input, index, content_start, scan_from, next, prefix, &mut out) {
                            ScanStep::Advance { next_index, c1 } => {
                                index = next_index;
                                c1_introducer = c1;
                            }
                            ScanStep::NeedMore => {
                                self.buffer_partial(prefix, &input[index..]);
                                return out;
                            }
                        }
                    }
                    _ => match find_escape_end(&input, index + 1) {
                        Some(end) => {
                            if next != b'Z' {
                                out.extend_from_slice(&input[index..end]);
                            }
                            index = end;
                        }
                        None => {
                            self.buffer_partial(&[], &input[index..]);
                            return out;
                        }
                    },
                }
                continue;
            }

            let next_esc = input[index..]
                .iter()
                .position(|&b| b == 0x1b)
                .map_or(input.len(), |off| index + off);
            out.extend_from_slice(&input[index..next_esc]);
            index = next_esc;
        }

        if !c1_introducer.is_empty() {
            self.pending.extend_from_slice(c1_introducer);
        }
        out
    }
}

#[cfg(test)]
#[test]
fn discards_oversized_incomplete_sequences_and_resumes_text() {
    for (prefix, byte) in [(b"\x1b]", b'a'), (b"\x1b[", b'1'), (b"\x1b ", b' ')] {
        let mut sanitizer = VtHistorySanitizer::new();
        assert!(sanitizer.push(prefix).is_empty());
        assert!(sanitizer.push(&vec![byte; 16 * 1024 - 2]).is_empty());
        assert_eq!(sanitizer.pending_len(), 16 * 1024);
        assert!(sanitizer.push(&[byte]).is_empty());
        assert_eq!(sanitizer.pending_len(), 0);
        assert_eq!(sanitizer.push(b"plain"), b"plain");
    }
}

enum ScanStep {
    Advance { next_index: usize, c1: &'static [u8] },
    NeedMore,
}

struct C1Effect {
    next: &'static [u8],
    query: bool,
    safe: Vec<u8>,
}

fn c1_effect_at(input: &[u8], start: usize) -> Option<(usize, C1Effect)> {
    let b0 = *input.get(start)?;
    let width = match b0 {
        0x80..=0x9f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    let end = start + width;
    let slice = input.get(start..end)?;
    let mut next: Option<&'static [u8]> = None;
    let mut query = false;
    let mut safe = Vec::new();
    for &byte in slice.iter().skip(usize::from(width > 1)) {
        if !(0x80..=0xbf).contains(&byte) && width > 1 {
            return None;
        }
        if matches!(next, Some(b"")) {
            safe.extend_from_slice("\u{fffd}".as_bytes());
        } else if matches!(next, Some(b"\x1b]")) {
            // OSC continues absorbing replacement bytes.
        } else if byte == 0x9b {
            next = Some(b"\x1b[");
        } else if byte == 0x9d {
            next = Some(b"\x1b]");
        } else if byte == 0x90 {
            next = Some(b"\x1bP");
        } else if matches!(byte, 0x98 | 0x9e | 0x9f) {
            next = Some(b"\x1b_");
        } else if byte < 0xa0 {
            next = Some(b"");
            query = byte == 0x9a;
            safe.clear();
            if !query && byte != 0x9c {
                safe.push(0x1b);
                safe.push(byte.saturating_sub(0x40));
            }
        }
    }
    next.map(|n| (end, C1Effect { next: n, query, safe }))
}

fn scan_csi(
    input: &[u8],
    index: usize,
    content_start: usize,
    prefix: &[u8],
    out: &mut Vec<u8>,
) -> ScanStep {
    let mut cursor = content_start;
    let mut body = Vec::new();
    let mut executed = Vec::new();
    while cursor < input.len() {
        let byte = input[cursor];
        let cancelled = byte == 0x18 || byte == 0x1a;
        if cancelled || (0x40..=0x7e).contains(&byte) {
            if cancelled || !should_strip_csi(&body, byte) {
                out.extend_from_slice(prefix);
                out.extend_from_slice(&input[index..=cursor]);
            } else {
                out.extend_from_slice(&executed);
            }
            return ScanStep::Advance { next_index: cursor + 1, c1: &[] };
        }
        if byte >= 0x80 {
            if let Some((end, c1)) = c1_effect_at(input, cursor) {
                if c1.next.is_empty() && !c1.query {
                    out.extend_from_slice(prefix);
                    out.extend_from_slice(&input[index..end]);
                } else {
                    out.extend_from_slice(&executed);
                    out.extend_from_slice(&c1.safe);
                }
                return ScanStep::Advance { next_index: end, c1: c1.next };
            }
            cursor += 1;
            continue;
        }
        if byte == 0x1b {
            out.extend_from_slice(&executed);
            return ScanStep::Advance { next_index: cursor, c1: &[] };
        }
        if byte < 0x10 {
            executed.push(byte);
        } else if (0x20..0x7f).contains(&byte) {
            body.push(byte);
        }
        cursor += 1;
    }
    ScanStep::NeedMore
}

fn scan_string(
    input: &[u8],
    index: usize,
    content_start: usize,
    scan_from: usize,
    intro: u8,
    prefix: &[u8],
    out: &mut Vec<u8>,
) -> ScanStep {
    let is_osc = intro == b']';
    let Some((end, c1_hit)) = find_string_end(input, scan_from, is_osc) else {
        return ScanStep::NeedMore;
    };
    let c1_pos = c1_hit.as_ref().map(|(pos, _)| *pos).unwrap_or(end);
    let mut raw_content = Vec::new();
    if prefix.len() > 2 {
        raw_content.extend_from_slice(&prefix[2..]);
    }
    raw_content.extend_from_slice(&input[content_start..c1_pos]);
    let content = strip_string_terminator(&raw_content);
    let strip = (is_osc && should_strip_osc(content)) || (intro == b'P' && should_strip_dcs(content));

    match c1_hit {
        None => {
            if !strip {
                out.extend_from_slice(prefix);
                out.extend_from_slice(&input[index..end]);
            }
            ScanStep::Advance { next_index: end, c1: &[] }
        }
        Some((pos, effect)) => {
            if !strip && effect.next.is_empty() && !effect.query {
                out.extend_from_slice(prefix);
                out.extend_from_slice(&input[index..end]);
            } else {
                if !strip {
                    out.extend_from_slice(prefix);
                    out.extend_from_slice(&input[index..pos]);
                    out.extend_from_slice(&[0xc2, 0x9c]);
                }
                out.extend_from_slice(&effect.safe);
            }
            ScanStep::Advance { next_index: end, c1: effect.next }
        }
    }
}

fn find_string_end(input: &[u8], start: usize, is_osc: bool) -> Option<(usize, Option<(usize, C1Effect)>)> {
    let mut idx = start;
    while idx < input.len() {
        let byte = input[idx];
        if (is_osc && byte == 0x07) || byte == 0x18 || byte == 0x1a {
            return Some((idx + 1, None));
        }
        if byte == 0x1b {
            let next = *input.get(idx + 1)?;
            return Some((if next == b'\\' { idx + 2 } else { idx }, None));
        }
        if byte >= 0x80
            && !is_osc
            && let Some((end, effect)) = c1_effect_at(input, idx)
        {
            return Some((end, Some((idx, effect))));
        }
        idx += 1;
    }
    None
}

fn find_escape_end(input: &[u8], start: usize) -> Option<usize> {
    let mut cursor = start;
    while cursor < input.len() && (0x20..=0x2f).contains(&input[cursor]) {
        cursor += 1;
    }
    let byte = *input.get(cursor)?;
    if byte == 0x1b {
        return Some(cursor);
    }
    Some(if (0x30..=0x7e).contains(&byte) { cursor + 1 } else { start + 1 })
}

fn strip_string_terminator(value: &[u8]) -> &[u8] {
    if value.ends_with(b"\x1b\\") || value.ends_with(&[0xc2, 0x9c]) {
        &value[..value.len() - 2]
    } else if matches!(value.last(), Some(0x07 | 0x9c)) {
        &value[..value.len() - 1]
    } else {
        value
    }
}

fn should_strip_csi(body: &[u8], final_byte: u8) -> bool {
    match final_byte {
        b'n' => true,
        b'R' => body.iter().all(|b| matches!(b, b'0'..=b'9' | b';' | b'?')),
        b'c' => body.iter().all(|b| matches!(b, b'>' | b'=' | b'0'..=b'9' | b';' | b'?')),
        b'p' | b'y' => body.last() == Some(&b'$')
            && body[..body.len().saturating_sub(1)]
                .iter()
                .all(|b| matches!(b, b'0'..=b'9' | b';' | b'?')),
        b'q' => body.first() == Some(&b'>')
            && body[1..].iter().all(|b| matches!(b, b'0'..=b'9' | b';')),
        b'u' => body.first() == Some(&b'?'),
        _ => false,
    }
}

fn should_strip_dcs(content: &[u8]) -> bool {
    let rest = match content.first() {
        Some(b'0' | b'1') => &content[1..],
        _ => content,
    };
    matches!(rest.first(), Some(b'$' | b'+')) && matches!(rest.get(1), Some(b'q' | b'r'))
}

fn should_strip_osc(content: &[u8]) -> bool {
    if content == crate::activity::PROBE || content.starts_with(b"52;") {
        return true;
    }
    if content.starts_with(b"0;?") || content.starts_with(b"1;?") || content.starts_with(b"2;?") {
        return true;
    }
    for prefix in [b"10;".as_slice(), b"11;", b"12;"] {
        if let Some(rest) = content.strip_prefix(prefix) {
            return rest.starts_with(b"?") || rest.starts_with(b"rgb:");
        }
    }
    false
}

