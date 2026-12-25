//! Path expansion, attachment directory glob guard, and candidate path extraction.

use std::collections::HashSet;
use std::path::Path;

use serde_json::Value;

use crate::fs_util::home_directory;
use crate::readonly_guard::{
    PATH_INPUT_KEYS, SEARCH_COMMANDS_WITH_PATTERN_FIRST, is_path_inside_dir,
    normalize_path_for_guard,
};

fn has_glob_meta(value: &str) -> bool {
    value.bytes().any(|b| matches!(b, b'*' | b'?' | b'[' | b']' | b'{' | b'}'))
}

fn is_glob_boundary(b: u8) -> bool {
    matches!(b, b'/' | b'*' | b'?' | b'[' | b']' | b'{' | b'}')
}

fn has_windows_drive_prefix_local(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || bytes[2] == b'/' || bytes[2] == b'\\')
}

pub fn expand_home_prefix(raw_path: &str) -> String {
    let Some(home) = home_directory() else {
        return raw_path.to_owned();
    };
    if raw_path == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = raw_path.strip_prefix("~/").or_else(|| raw_path.strip_prefix("~\\")) {
        return home.join(rest).to_string_lossy().into_owned();
    }
    if let Some(rest) = raw_path
        .strip_prefix("$HOME/")
        .or_else(|| raw_path.strip_prefix("$HOME\\"))
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    if let Some(rest) = raw_path
        .strip_prefix("${HOME}/")
        .or_else(|| raw_path.strip_prefix("${HOME}\\"))
    {
        return home.join(rest).to_string_lossy().into_owned();
    }
    if raw_path.len() >= 14
        && raw_path.as_bytes()[..13].eq_ignore_ascii_case(b"%userprofile%")
        && matches!(raw_path.as_bytes()[13], b'/' | b'\\')
    {
        return home.join(&raw_path[14..]).to_string_lossy().into_owned();
    }
    raw_path.to_owned()
}

/// Case-insensitive wildcard matcher supporting `*` and `?` without regex.
pub(crate) fn glob_segment_matches(pattern: &str, candidate: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let s: Vec<char> = candidate.to_lowercase().chars().collect();
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = si;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            si = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn contains_dir_base_with_glob_boundaries(haystack_lower: &str, dir_base_lower: &str) -> bool {
    if dir_base_lower.is_empty() {
        return false;
    }
    let h = haystack_lower.as_bytes();
    let needle = dir_base_lower.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack_lower[start..].find(dir_base_lower) {
        let abs = start + pos;
        let left_ok = abs == 0 || is_glob_boundary(h[abs - 1]);
        let right = abs + needle.len();
        let right_ok = right == h.len() || is_glob_boundary(h[right]);
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn posix_basename(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

pub(crate) fn is_glob_targeting_attachments_dir(
    raw_target: &str,
    norm_attachments_dir: &str,
) -> bool {
    let trimmed = raw_target.trim();
    if !has_glob_meta(trimmed) {
        return false;
    }
    let expanded = expand_home_prefix(trimmed);
    let unified = expanded.replace('\\', "/");
    let unified_lower = unified.to_lowercase();
    let dir_base = posix_basename(norm_attachments_dir).to_lowercase();
    if contains_dir_base_with_glob_boundaries(&unified_lower, &dir_base) {
        return true;
    }
    let Some(first_glob_idx) = unified_lower
        .bytes()
        .position(|b| matches!(b, b'*' | b'?' | b'[' | b']' | b'{' | b'}'))
    else {
        return false;
    };
    if first_glob_idx == 0 {
        return false;
    }
    let before_glob = &unified[..first_glob_idx];
    let Some(last_slash) = before_glob.rfind('/') else {
        return false;
    };
    let prefix_slice = &before_glob[..last_slash];
    let static_dir_raw = if last_slash == 0 {
        String::from("/")
    } else if prefix_slice.len() == 2
        && prefix_slice.as_bytes()[0].is_ascii_alphabetic()
        && prefix_slice.as_bytes()[1] == b':'
    {
        format!("{prefix_slice}/")
    } else {
        prefix_slice.to_owned()
    };
    let norm_static_dir = normalize_path_for_guard(&static_dir_raw);
    if norm_static_dir.is_empty() {
        return false;
    }
    if is_path_inside_dir(&norm_static_dir, norm_attachments_dir) {
        return true;
    }
    if !is_path_inside_dir(norm_attachments_dir, &norm_static_dir) {
        return false;
    }
    let static_prefix = if norm_static_dir.ends_with('/') {
        norm_static_dir
    } else {
        format!("{norm_static_dir}/")
    };
    let relative_to_attachments = &norm_attachments_dir[static_prefix.len()..];
    let first_rel_segment = relative_to_attachments.split('/').next().unwrap_or("");
    let remaining_glob = &unified_lower[last_slash + 1..];
    if remaining_glob.contains("**") {
        return true;
    }
    let first_glob_segment = remaining_glob.split('/').next().unwrap_or("");
    !first_rel_segment.is_empty() && glob_segment_matches(first_glob_segment, first_rel_segment)
}

pub fn is_blocked_read_only_path_access(
    target_path: &str,
    attachments_dir: Option<&str>,
    allowed_attachment_paths: Option<&HashSet<String>>,
) -> bool {
    let raw_attachments_dir = attachments_dir.map(str::trim).unwrap_or("");
    let raw_target = target_path.trim();
    if raw_attachments_dir.is_empty() || raw_target.is_empty() {
        return false;
    }
    let norm_attachments_dir = normalize_path_for_guard(raw_attachments_dir);
    if norm_attachments_dir.is_empty() {
        return false;
    }
    if is_glob_targeting_attachments_dir(raw_target, &norm_attachments_dir) {
        return true;
    }
    let norm_target = normalize_path_for_guard(&expand_home_prefix(raw_target));
    if !is_path_inside_dir(&norm_target, &norm_attachments_dir) {
        return false;
    }
    if norm_target == norm_attachments_dir {
        return true;
    }
    let Some(allowed_set) = allowed_attachment_paths else {
        return true;
    };
    if allowed_set.is_empty() {
        return true;
    }
    !allowed_set
        .iter()
        .any(|allowed| normalize_path_for_guard(allowed) == norm_target)
}

fn collect_candidate_paths(
    value: &Value,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    depth: usize,
) {
    if depth > 4 {
        return;
    }
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{')
                && trimmed.ends_with('}')
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
            {
                collect_candidate_paths(&parsed, out, seen, depth + 1);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_candidate_paths(item, out, seen, depth + 1);
            }
        }
        Value::Object(map) => {
            for (key, entry) in map {
                if PATH_INPUT_KEYS.contains(&key.as_str()) || key == "paths" {
                    if let Some(s) = entry.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                            out.push(trimmed.to_owned());
                        }
                    } else if let Some(arr) = entry.as_array() {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                let trimmed = s.trim();
                                if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                                    out.push(trimmed.to_owned());
                                }
                            }
                        }
                    }
                } else if entry.is_object() || entry.is_array() || entry.is_string() {
                    collect_candidate_paths(entry, out, seen, depth + 1);
                }
            }
        }
        _ => {}
    }
}

pub fn extract_candidate_paths_from_tool_input(tool_input: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    collect_candidate_paths(tool_input, &mut out, &mut seen, 0);
    out
}

fn is_absolute_or_drive_path(value: &str) -> bool {
    Path::new(value).is_absolute()
        || has_windows_drive_prefix_local(value)
        || value.starts_with('/')
        || value.starts_with("\\\\")
}

fn is_relative_attachment_segment_ref(token: &str, attachments_base: &str) -> bool {
    if attachments_base.is_empty() {
        return false;
    }
    token
        .replace('\\', "/")
        .split('/')
        .any(|seg| !seg.is_empty() && seg.to_lowercase() == attachments_base)
}

pub(crate) fn is_blocked_command_segment_attachment_access(
    tokens: &[String],
    attachments_dir: &str,
    allowed_attachment_paths: Option<&HashSet<String>>,
) -> bool {
    let head_lower = tokens.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    let head = head_lower.strip_suffix(".exe").unwrap_or(&head_lower);
    let norm_attachments_dir = normalize_path_for_guard(attachments_dir);
    let attachments_base = posix_basename(&norm_attachments_dir).to_lowercase();
    let is_search_cmd = SEARCH_COMMANDS_WITH_PATTERN_FIRST.contains(&head);
    let mut has_explicit_pattern_flag = false;
    let mut positional_index = 0usize;

    for raw_token in tokens.iter().skip(1) {
        let token = raw_token.trim();
        if token.is_empty() {
            continue;
        }
        let is_flag = token.starts_with('-');
        let mut candidates: Vec<&str> = Vec::new();
        if is_flag {
            let lower = token.to_ascii_lowercase();
            if matches!(lower.as_str(), "-e" | "-f" | "--regexp" | "--file" | "-pattern")
                || lower.starts_with("--regexp=")
                || lower.starts_with("--file=")
                || lower.starts_with("-pattern=")
            {
                has_explicit_pattern_flag = true;
            }
            if let Some(eq) = token.find('=')
                && eq > 0
                && eq + 1 < token.len()
            {
                candidates.push(&token[eq + 1..]);
            }
        } else {
            candidates.push(token);
            positional_index += 1;
        }
        for candidate in candidates {
            if is_blocked_read_only_path_access(
                candidate,
                Some(attachments_dir),
                allowed_attachment_paths,
            ) {
                return true;
            }
            let expanded = expand_home_prefix(candidate);
            let is_pattern_pos =
                !is_flag && is_search_cmd && !has_explicit_pattern_flag && positional_index == 1;
            if !is_pattern_pos
                && !is_absolute_or_drive_path(&expanded)
                && is_relative_attachment_segment_ref(candidate, &attachments_base)
            {
                let resolved = normalize_path_for_guard(&expanded);
                let is_allowlisted = resolved != norm_attachments_dir
                    && allowed_attachment_paths.is_some_and(|allowed| {
                        allowed.iter().any(|a| normalize_path_for_guard(a) == resolved)
                    });
                if !is_allowlisted {
                    return true;
                }
            }
        }
    }
    false
}
