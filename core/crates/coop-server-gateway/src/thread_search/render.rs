//! @layer L3
//! @purpose Extract searchable text for the supported chat Markdown subset.
//! @invariants Reject renderer-specific constructs before publishing any match.
//! @public-surface segments

use super::{Result, unavailable};
use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

const BOOTSTRAP: &str = "[User attached one or more files without additional text. Respond using the conversation context and the attached files.]";

struct Patterns {
    heading: Regex,
    list: Regex,
    inline: Regex,
    special: Regex,
    skill: Regex,
    file: Regex,
    location: Regex,
}

static PATTERNS: LazyLock<std::result::Result<Patterns, regex::Error>> = LazyLock::new(|| {
    Ok(Patterns {
        heading: Regex::new(r"^ {0,3}#{1,6}\s+(.+)$")?,
        list: Regex::new(r"^\s*(?:[-+*]|\d{1,9}[.)])\s+(?:\[[ xX]\]\s+)?")?,
        inline: Regex::new(
            r"\\[[:punct:]]|(!?)\[([^\[\]]*)\]\(([^()]*)\)|\x60([^\x60]+)\x60|\*\*([^*]+)\*\*|__([^_]+)__|~~([^~]+)~~|\*([^*]+)\*|_([^_]+)_|&(?:amp|lt|gt|quot|apos|#39);",
        )?,
        special: Regex::new(
            r"(?i)</?[a-z][\w-]*(?:\s|/?>)|<!--|coop-citation:|::[a-z][\w-]*\[|★ Insight|^\s*\[[^\]]+\]:|\]\[|&(?:#\d+|#x[0-9a-f]+|[a-z]+);",
        )?,
        skill: Regex::new(r"^\p{Sc}([a-zA-Z0-9][a-zA-Z0-9:_-]*)$")?,
        file: Regex::new(
            r"^(?:\.{0,2}[\\/]|[A-Za-z]:[\\/])|[/\\][^/\\]*\.[a-zA-Z0-9]+|(?:#L|:)\d+$",
        )?,
        location: Regex::new(
            r"^(.*?)(?:(?:#L|:)([1-9]\d*)(?:(?:C|:)([1-9]\d*)|-L?([1-9]\d*))?)?$",
        )?,
    })
});

fn unsupported() -> crate::GatewayError {
    unavailable("Thread search requires unsupported rich text rendering")
}

fn prose(
    out: &mut String,
    s: &str,
    skills: &HashMap<String, String>,
    patterns: &Patterns,
) -> Result<()> {
    if s.contains("](") || patterns.special.is_match(s) {
        return Err(unsupported());
    }
    if skills.is_empty() {
        out.push_str(s);
    } else {
        for chunk in s.split_inclusive(char::is_whitespace) {
            let word = chunk.trim_end();
            let label = patterns
                .skill
                .captures(word)
                .and_then(|c| skills.get(&c[1]));
            out.push_str(label.map_or(word, String::as_str));
            out.push_str(&chunk[word.len()..]);
        }
    }
    Ok(())
}

fn file_label(
    href: &str,
    label: &str,
    files: &mut HashMap<String, String>,
    p: &Patterns,
) -> Result<String> {
    let normalized = href.replace('\\', "/");
    let captures = p.location.captures(&normalized).ok_or_else(unsupported)?;
    let path = &captures[1];
    if path.starts_with("//")
        || path.contains("://")
        || path.contains(['%', '#', '?', '&', '<', '>'])
        || path.contains(char::is_whitespace)
        || path.contains("/../")
    {
        return Err(unsupported());
    }
    let name = path
        .rsplit('/')
        .next()
        .filter(|s| s.contains('.') && !s.ends_with('.'))
        .ok_or_else(unsupported)?;
    // Parent suffixes for colliding basenames depend on resolving every path against the viewer cwd.
    if files
        .insert(name.to_owned(), path.to_owned())
        .is_some_and(|prev| prev != path)
    {
        return Err(unsupported());
    }
    let mut visible = String::new();
    if !label.is_empty() && label != href && label != path && !path.ends_with(&format!("/{label}"))
    {
        if label.contains(['*', '~', '\x60', ':', '#']) {
            return Err(unsupported());
        }
        visible.push_str(label);
        visible.push(' ');
    }
    visible.push_str(name);
    if let Some(line) = captures.get(2) {
        visible.push_str(" · L");
        visible.push_str(line.as_str());
        if let Some(column) = captures.get(3) {
            visible.push_str(":C");
            visible.push_str(column.as_str());
        } else if let Some(end) = captures.get(4) {
            visible.push('–');
            visible.push_str(end.as_str());
        }
    }
    Ok(visible)
}

fn inline(
    line: &str,
    out: &mut String,
    result: &mut Vec<String>,
    skills: &HashMap<String, String>,
    p: &Patterns,
    user: bool,
    files: &mut HashMap<String, String>,
) -> Result<()> {
    let mut cursor = 0;
    for m in p.inline.captures_iter(line) {
        let token = m.get(0).ok_or_else(unsupported)?;
        let (start, end) = (token.start(), token.end());
        prose(out, &line[cursor..start], skills, p)?;
        cursor = end;
        if let Some(href) = m.get(3) {
            let uri = href.as_str();
            if user && uri.starts_with("coop-context://v1/") {
                result.push(std::mem::take(out));
            } else if uri.starts_with("https://")
                || uri.starts_with("http://")
                || uri.starts_with("mailto:")
                || uri.starts_with("data:image/")
            {
                if m[1].is_empty() {
                    if m[2].contains(['*', '~', '\x60']) {
                        return Err(unsupported());
                    }
                    out.push_str(&m[2]);
                }
            } else if m[1].is_empty() && p.file.is_match(uri) {
                out.push_str(&file_label(uri, &m[2], files, p)?);
            } else {
                return Err(unsupported());
            }
        } else if let Some(code) = m.get(4) {
            let code = code.as_str();
            if !code.contains(char::is_whitespace) && !code.contains("://") && p.file.is_match(code)
            {
                out.push_str(&file_label(code, "", files, p)?);
            } else {
                out.push_str(code);
            }
        } else if let Some(inner) = (5..=9).find_map(|i| m.get(i)) {
            if token.as_str().starts_with('_')
                && (line[..start].ends_with(char::is_alphanumeric)
                    || line[end..].starts_with(char::is_alphanumeric))
            {
                out.push_str(token.as_str());
            } else {
                prose(out, inner.as_str(), skills, p)?;
            }
        } else {
            out.push_str(match token.as_str() {
                "&amp;" => "&",
                "&lt;" => "<",
                "&gt;" => ">",
                "&quot;" => "\"",
                "&apos;" | "&#39;" => "'",
                escaped => &escaped[1..],
            });
        }
    }
    prose(out, &line[cursor..], skills, p)
}

pub(super) fn segments(
    kind: &str,
    text: &str,
    skills: &HashMap<String, String>,
) -> Result<Vec<String>> {
    let p = PATTERNS.as_ref().map_err(|_| unsupported())?;
    let user = kind == "user_message";
    let plan = kind == "proposed_plan";
    if user
        && (text == BOOTSTRAP
            || text
                .get(..11)
                .is_some_and(|s| s.eq_ignore_ascii_case("Ultrathink:"))
                && text[11..].trim_start() == BOOTSTRAP)
    {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    let mut files = HashMap::new();
    let mut lines = text.lines().peekable();
    let empty = HashMap::new();
    let skills = if plan {
        let title = text
            .lines()
            .find_map(|l| p.heading.captures(l).map(|c| c[1].trim().to_owned()));
        result.push(title.unwrap_or_else(|| "Proposed plan".to_owned()));
        if lines.peek().is_some_and(|s| p.heading.is_match(s)) {
            lines.next();
        }
        while lines.peek().is_some_and(|s| s.trim().is_empty()) {
            lines.next();
        }
        if lines
            .peek()
            .and_then(|s| p.heading.captures(s))
            .is_some_and(|c| c[1].trim().eq_ignore_ascii_case("summary"))
        {
            lines.next();
        }
        &empty
    } else {
        skills
    };
    let mut out = String::new();
    let mut fence = None;
    for line in lines {
        let trimmed = line.trim_start();
        if let Some(delimiter) = fence {
            if trimmed.trim_end() == delimiter {
                result.push(std::mem::take(&mut out));
                fence = None;
            } else {
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        let flush = |out: &mut String, result: &mut Vec<String>| {
            if !out.is_empty() {
                result.push(std::mem::take(out));
            }
        };
        if trimmed.starts_with("\x60\x60\x60") || trimmed.starts_with("~~~") {
            flush(&mut out, &mut result);
            fence = Some(&trimmed[..3]);
            continue;
        }
        if trimmed.is_empty() || matches!(trimmed, "---" | "***" | "___") {
            flush(&mut out, &mut result);
            continue;
        }
        let heading = p.heading.captures(line);
        let list = p.list.find(line);
        let block = heading.is_some() || list.is_some() || trimmed.starts_with("> ");
        if user || block {
            flush(&mut out, &mut result);
        }
        if !out.is_empty() {
            out.push(' ');
        }
        let body = if let Some(title) = &heading {
            &title[1]
        } else if let Some(marker) = list {
            &line[marker.end()..]
        } else {
            trimmed.strip_prefix("> ").unwrap_or(trimmed)
        };
        inline(
            body.trim_end(),
            &mut out,
            &mut result,
            if heading.is_some() { &empty } else { skills },
            p,
            user,
            &mut files,
        )?;
        if block || line.ends_with("  ") {
            flush(&mut out, &mut result);
        }
    }
    if !out.is_empty() {
        result.push(out);
    }
    Ok(result)
}
