//! Rust and C/C++ lexical masker and #[cfg(test)] / #[test] item stripper.
use crate::Result;
use regex::Regex;

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn mask_non_newlines(buf: &mut [u8], start: usize, end: usize) {
    for b in &mut buf[start..end] {
        if *b != b'\n' {
            *b = b' ';
        }
    }
}

fn rust_raw_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes[start] != b'r' {
        return None;
    }
    if start > 0 && is_ident_byte(bytes[start - 1]) {
        let ok_prefix = matches!(bytes[start - 1], b'b' | b'c')
            && (start < 2 || !is_ident_byte(bytes[start - 2]));
        if !ok_prefix {
            return None;
        }
    }
    let mut j = start + 1;
    while j < bytes.len() && bytes[j] == b'#' {
        j += 1;
    }
    if bytes.get(j) != Some(&b'"') {
        return None;
    }
    let hashes = j - (start + 1);
    let mut k = j + 1;
    while k < bytes.len() {
        if bytes[k] == b'"'
            && k + hashes < bytes.len()
            && bytes[k + 1..=k + hashes].iter().all(|&c| c == b'#')
        {
            return Some(k + 1 + hashes);
        }
        k += 1;
    }
    Some(bytes.len())
}

fn cpp_raw_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes[start] != b'R' || bytes.get(start + 1) != Some(&b'"') {
        return None;
    }
    if start > 0 && is_ident_byte(bytes[start - 1]) {
        return None;
    }
    let delim_start = start + 2;
    let mut j = delim_start;
    while j < bytes.len() && j - delim_start <= 16 && bytes[j] != b'(' {
        if matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n' | b')' | b'\\') {
            return None;
        }
        j += 1;
    }
    if bytes.get(j) != Some(&b'(') {
        return None;
    }
    let delim = &bytes[delim_start..j];
    let mut k = j + 1;
    while k < bytes.len() {
        if bytes[k] == b')'
            && bytes[k + 1..].starts_with(delim)
            && bytes.get(k + 1 + delim.len()) == Some(&b'"')
        {
            return Some(k + 2 + delim.len());
        }
        k += 1;
    }
    Some(bytes.len())
}

fn char_literal_end(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    if bytes.get(start) != Some(&b'\'') {
        return None;
    }
    if bytes.get(start + 1) == Some(&b'\\') {
        let mut j = start + 3;
        let limit = bytes.len().min(start + 16);
        while j < limit && bytes[j] != b'\n' {
            if bytes[j] == b'\'' {
                return Some(j + 1);
            }
            j += 1;
        }
        return None;
    }
    let ch = source[start + 1..].chars().next()?;
    if matches!(ch, '\'' | '\\' | '\n' | '\r') {
        return None;
    }
    let end_quote = start + 1 + ch.len_utf8();
    (bytes.get(end_quote) == Some(&b'\'')).then_some(end_quote + 1)
}

pub(super) fn scan_lex(source: &str, is_rust: bool) -> (String, String) {
    let bytes = source.as_bytes();
    let mut code = bytes.to_vec();
    let mut comments = vec![b' '; bytes.len()];
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            comments[idx] = b'\n';
        }
    }
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"//") {
            let end = bytes[i..].iter().position(|&b| b == b'\n').map_or(bytes.len(), |off| i + off);
            comments[i..end].copy_from_slice(&bytes[i..end]);
            mask_non_newlines(&mut code, i, end);
            i = end;
        } else if bytes[i..].starts_with(b"/*") {
            let start = i;
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if is_rust && bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            comments[start..i].copy_from_slice(&bytes[start..i]);
            mask_non_newlines(&mut code, start, i);
        } else if is_rust && let Some(end) = rust_raw_string_end(bytes, i) {
            mask_non_newlines(&mut code, i, end);
            i = end;
        } else if !is_rust && let Some(end) = cpp_raw_string_end(bytes, i) {
            mask_non_newlines(&mut code, i, end);
            i = end;
        } else if bytes[i] == b'"' {
            let start = i;
            i += 1;
            let mut escaped = false;
            while i < bytes.len() {
                let c = bytes[i];
                i += 1;
                if escaped { escaped = false; } else if c == b'\\' { escaped = true; } else if c == b'"' { break; }
            }
            mask_non_newlines(&mut code, start, i);
        } else if let Some(end) = char_literal_end(source, i) {
            mask_non_newlines(&mut code, i, end);
            i = end;
        } else {
            i += 1;
        }
    }
    let to_str = |buf: Vec<u8>| {
        String::from_utf8(buf).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
    };
    (to_str(code), to_str(comments))
}

fn skip_following_attrs(bytes: &[u8], mut pos: usize) -> usize {
    loop {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() { pos += 1; }
        if bytes.get(pos) != Some(&b'#') { return pos; }
        let mut cur = pos + 1;
        while cur < bytes.len() && bytes[cur].is_ascii_whitespace() { cur += 1; }
        if bytes.get(cur) != Some(&b'[') { return pos; }
        let mut depth = 0usize;
        while cur < bytes.len() {
            match bytes[cur] {
                b'[' => depth += 1,
                b']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 { pos = cur + 1; break; }
                }
                _ => {}
            }
            cur += 1;
        }
        if depth != 0 { return pos; }
    }
}

fn preceding_attrs_start(bytes: &[u8], mut start: usize) -> usize {
    loop {
        let mut end = start;
        while end > 0 && bytes[end - 1].is_ascii_whitespace() { end -= 1; }
        if end == 0 || bytes[end - 1] != b']' { return start; }
        let mut depth = 0usize;
        let mut cur = end;
        while cur > 0 {
            cur -= 1;
            match bytes[cur] {
                b']' => depth += 1,
                b'[' => { depth = depth.saturating_sub(1); if depth == 0 { break; } }
                _ => {}
            }
        }
        if depth != 0 { return start; }
        let mut hash = cur;
        while hash > 0 && bytes[hash - 1].is_ascii_whitespace() { hash -= 1; }
        if hash > 0 && bytes[hash - 1] == b'#' { start = hash - 1; } else { return start; }
    }
}

pub(super) fn strip_rust_cfg_test(text: &str) -> Result<String> {
    let (masked, _) = scan_lex(text, true);
    let inner_cfg = Regex::new(r"#\s*!\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")?;
    if inner_cfg.is_match(&masked) {
        return Ok(String::new());
    }
    let marker = Regex::new(
        r"#\s*\[\s*(?:cfg\s*\(\s*test\s*\)|(?:[\w:]+\s*::\s*)?test(?:\s*\([^)]*\))?)\s*\]",
    )?;
    let bytes = masked.as_bytes();
    let mut spans: Vec<(usize, usize)> = vec![];
    for m in marker.find_iter(&masked) {
        let start = preceding_attrs_start(bytes, m.start());
        let mut pos = skip_following_attrs(bytes, m.end());
        let (mut parens, mut brackets) = (0usize, 0usize);
        let mut brace = None;
        let mut semi = None;
        while pos < bytes.len() {
            match bytes[pos] {
                b'(' => parens += 1,
                b')' => parens = parens.saturating_sub(1),
                b'[' => brackets += 1,
                b']' => brackets = brackets.saturating_sub(1),
                b';' if parens == 0 && brackets == 0 => {
                    semi = Some(pos);
                    break;
                }
                b'{' if parens == 0 && brackets == 0 => {
                    brace = Some(pos);
                    break;
                }
                _ => {}
            }
            pos += 1;
        }
        if let Some(s) = semi {
            spans.push((start, s + 1));
            continue;
        }
        let Some(open) = brace else { continue };
        let mut depth = 0usize;
        let mut end = None;
        for (idx, &b) in bytes.iter().enumerate().skip(open) {
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let mut after = idx + 1;
                    if bytes.get(after) == Some(&b';') {
                        after += 1;
                    }
                    end = Some(after);
                    break;
                }
            }
        }
        if let Some(e) = end {
            spans.push((start, e));
        }
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = vec![];
    for (s, e) in spans {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (s, e) in merged {
        out.push_str(&text[cursor..s]);
        cursor = e;
    }
    out.push_str(&text[cursor..]);
    Ok(out)
}
