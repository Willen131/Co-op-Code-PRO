//! Codex `config.toml` sanitizer matching `CodexHomeLayout.ts:425-463`.

const ISOLATED_TOP_LEVEL_KEYS: &[&str] = &[
    "openai_base_url",
    "model_provider",
    "model_catalog_json",
    "model_context_window",
    "experimental_realtime_webrtc_call_base_url",
];

fn consume_table_ident<'a>(input: &'a str, expected: &[&str]) -> Option<&'a str> {
    let s = input.trim_start();
    if let Some(rest) = s.strip_prefix('"') {
        let end = rest.find('"')?;
        let ident = &rest[..end];
        if expected.contains(&ident) {
            return Some(&rest[end + 1..]);
        }
        return None;
    }
    if let Some(rest) = s.strip_prefix('\'') {
        let end = rest.find('\'')?;
        let ident = &rest[..end];
        if expected.contains(&ident) {
            return Some(&rest[end + 1..]);
        }
        return None;
    }
    for candidate in expected {
        if let Some(rest) = s.strip_prefix(candidate) {
            let next_is_word = rest
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            if !next_is_word {
                return Some(rest);
            }
        }
    }
    None
}

fn is_stripped_hooks_table(line: &str) -> bool {
    let rest = if let Some(r) = line.strip_prefix("[[") {
        r
    } else if let Some(r) = line.strip_prefix('[') {
        r
    } else {
        return false;
    };
    let Some(after_hooks) = consume_table_ident(rest, &["hooks"]) else {
        return false;
    };
    let Some(after_dot) = after_hooks.trim_start().strip_prefix('.') else {
        return false;
    };
    let Some(after_sub) = consume_table_ident(after_dot, &["Interrupt", "state"]) else {
        return false;
    };
    let tail = after_sub.trim_start();
    tail.starts_with(']') || tail.starts_with('.')
}

fn extract_top_level_key(line: &str) -> Option<&str> {
    let (key, rest) = if let Some(r) = line.strip_prefix('"') {
        let end = r.find('"')?;
        (&r[..end], &r[end + 1..])
    } else if let Some(r) = line.strip_prefix('\'') {
        let end = r.find('\'')?;
        (&r[..end], &r[end + 1..])
    } else {
        let end = line
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(line.len());
        if end == 0 {
            return None;
        }
        (&line[..end], &line[end..])
    };
    if key.is_empty() {
        return None;
    }
    rest.trim_start().starts_with('=').then_some(key)
}

/// Strips conflicting top-level provider/model keys and `[hooks.Interrupt]` / `[hooks.state]` tables.
pub fn sanitize_codex_config_toml(source: &str) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut depth: i32 = 0;
    let mut start = 0usize;
    let mut top_level = true;
    let mut strip_table = false;
    let mut kept = String::with_capacity(len);

    let mut flush = |end: usize| {
        let raw = &source[start..end];
        start = end;
        let line = raw.trim_start();
        if line.starts_with('[') {
            top_level = false;
            strip_table = is_stripped_hooks_table(line);
        }
        let isolated = top_level
            && extract_top_level_key(line)
                .is_some_and(|k| ISOLATED_TOP_LEVEL_KEYS.contains(&k));
        if !strip_table && !isolated {
            kept.push_str(raw);
        }
    };

    while i < len {
        if bytes[i..].starts_with(b"\"\"\"") {
            i += 3;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i..].starts_with(b"\"\"\"") {
                    i += 3;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if bytes[i..].starts_with(b"'''") {
            i += 3;
            if let Some(pos) = bytes[i..].windows(3).position(|w| w == b"'''") {
                i += pos + 3;
            } else {
                i = len;
            }
            continue;
        }
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < len && bytes[i] != b'\n' {
                    if bytes[i] == b'\\' && i + 1 < len {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
            }
            b'\'' => {
                i += 1;
                while i < len && bytes[i] != b'\n' {
                    if bytes[i] == b'\'' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            b'#' => {
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b']' | b'}' => {
                depth -= 1;
                i += 1;
            }
            b'\n' => {
                i += 1;
                if depth == 0 {
                    flush(i);
                }
            }
            _ => i += 1,
        }
    }
    flush(len);
    kept
}
