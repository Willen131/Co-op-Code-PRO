//! Cascading tool output folder and LRU-bounded #ref_ snapshot store with lineage authorization
//! Zero panics on UTF-8; >4 MiB outputs clamp head+tail so #ref_ never dangles immediately

use std::collections::{BTreeSet, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_OUTPUT_DIET_THRESHOLD_CHARS: usize = 3_000;

#[derive(Debug, Clone, Default)]
pub struct FoldToolOutputInput<'a> {
    pub text: &'a str,
    pub tool_name: Option<&'a str>,
    pub command: Option<&'a str>,
    pub exit_code: Option<i32>,
    pub workspace_root: Option<&'a str>,
    pub threshold_chars: Option<usize>,
    pub ref_id: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldToolOutputResult {
    pub text: String,
    pub folded: bool,
    pub original_chars: usize,
    pub folded_chars: usize,
    pub saved_chars: usize,
    pub estimated_tokens_saved: usize,
    pub summary_signals: Vec<String>,
}

pub fn estimate_tokens(chars: usize) -> usize {
    chars.div_ceil(4)
}

fn take_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

pub fn strip_ansi_and_progress(raw: &str) -> String {
    static ANSI_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static PROGRESS_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let no_ansi = ANSI_RE
        .get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)").ok())
        .as_ref()
        .map_or_else(|| raw.to_owned(), |re| re.replace_all(raw, "").into_owned());
    let progress_re = PROGRESS_RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏|/\\-]\s*)?(?:\d{1,3}%\s*[|\[\s█▓▒░=#>-]*\]?.*|(?:downloading|building|resolving|fetching|compiling)\b.*\d+%.*)$").ok()
    });
    let mut out = Vec::new();
    for line in no_ansi.split('\n') {
        let clean = line.strip_suffix('\r').unwrap_or(line);
        if !clean.contains('\r') {
            out.push(clean);
            continue;
        }
        let last = clean.split('\r').rfind(|seg| !seg.is_empty()).unwrap_or("");
        if !progress_re.as_ref().is_some_and(|re| re.is_match(last)) {
            out.push(last);
        }
    }
    out.join("\n")
}

fn deduplicate_consecutive_lines(lines: &[&str]) -> Vec<String> {
    let mut result = Vec::with_capacity(lines.len());
    let mut idx = 0;
    while idx < lines.len() {
        let current = lines[idx];
        let mut count = 1;
        while idx + count < lines.len() && lines[idx + count] == current {
            count += 1;
        }
        result.push(current.to_owned());
        if count > 2 && !current.trim().is_empty() {
            result.push(format!("  ... (repeated {count} times)"));
        } else if count == 2 {
            result.push(current.to_owned());
        }
        idx += count;
    }
    result
}

fn is_error_line(line: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:error|failed|fail|exception|fatal|assertionerror)\b|^FAIL\s|^\s*×\s|error TS\d+:").ok()
    })
    .as_ref()
    .is_some_and(|re| re.is_match(line))
}

fn is_warning_line(line: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b(?:warn|warning)\b").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(line))
}

fn is_internal_frame(line: &str) -> bool {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[/\\])node_modules[/\\]|^node:internal[/\\]|^internal[/\\]|\(node:internal[/\\]").ok()
    })
    .as_ref()
    .is_some_and(|re| re.is_match(line))
}

fn collect_signals(lines: &[String], exit_code: Option<i32>) -> Vec<String> {
    static ERR_CODE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let code_re = ERR_CODE_RE.get_or_init(|| {
        Regex::new(r"\b(SQLITE_BUSY|SQLITE_\w+|EPERM|ENOENT|EACCES|ECONNREFUSED|ETIMEDOUT|ENOMEM|TS\d{4,6}|ERR_[A-Z0-9_]+|AssertionError|TypeError|ReferenceError|SyntaxError)\b").ok()
    });
    let mut errors = 0usize;
    let mut warnings = 0usize;
    let mut codes = Vec::new();
    let mut seen_codes = HashSet::new();
    for line in lines {
        if is_error_line(line) {
            errors += 1;
        } else if is_warning_line(line) {
            warnings += 1;
        }
        if let Some(re) = code_re.as_ref() {
            for cap in re.captures_iter(line) {
                if codes.len() >= 4 {
                    break;
                }
                if let Some(m) = cap.get(1) {
                    let s = m.as_str().to_owned();
                    if seen_codes.insert(s.clone()) {
                        codes.push(s);
                    }
                }
            }
        }
    }
    let mut signals = Vec::new();
    if warnings > 0 {
        signals.push(format!("{warnings} warning{}", if warnings == 1 { "" } else { "s" }));
    }
    if errors > 0 {
        signals.push(format!("{errors} error{}", if errors == 1 { "" } else { "s" }));
    }
    signals.extend(codes);
    if let Some(code) = exit_code {
        signals.push(format!("exit={code}"));
    }
    signals
}

fn make_fold_tag(folded_lines: usize, ref_id: Option<&str>, signals: &[String]) -> String {
    let handle = ref_id.map_or_else(String::new, |id| format!(" -> #{id}"));
    let details = if signals.is_empty() {
        String::new()
    } else {
        format!(" | contains: {}", signals.join(", "))
    };
    let hint = if ref_id.is_some() {
        " | call coop_expand_ref to inspect"
    } else {
        ""
    };
    format!("[Folded {folded_lines} lines{handle}{details}{hint}]")
}

fn summarize_json_value(value: &Value, depth: usize) -> Value {
    match value {
        Value::Null => Value::String(String::from("null")),
        Value::Bool(_) => Value::String(String::from("boolean")),
        Value::Number(_) => Value::String(String::from("number")),
        Value::String(_) => Value::String(String::from("string")),
        Value::Array(arr) => {
            if depth >= 2 {
                return Value::String(format!("[Array({})]", arr.len()));
            }
            match arr.first() {
                None => Value::Array(Vec::new()),
                Some(first) => Value::Array(vec![summarize_json_value(first, depth + 1)]),
            }
        }
        Value::Object(map) => {
            if depth >= 2 {
                return Value::String(String::from("{...}"));
            }
            let summarized: serde_json::Map<String, Value> = map
                .iter()
                .take(12)
                .map(|(k, v)| (k.clone(), summarize_json_value(v, depth + 1)))
                .collect();
            Value::Object(summarized)
        }
    }
}

fn try_fold_json(text: &str, ref_id: Option<&str>) -> Option<String> {
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    let parsed: Value = serde_json::from_str(trimmed).ok()?;
    let total_lines = text.split('\n').count();
    match parsed {
        Value::Array(arr) => {
            let sample_val = Value::Array(arr.iter().take(2).cloned().collect());
            let sample_str = serde_json::to_string_pretty(&sample_val).ok()?;
            let schema = serde_json::to_string(&summarize_json_value(&Value::Array(arr.clone()), 0)).ok()?;
            let tag = make_fold_tag(total_lines, ref_id, &[format!("json_array({})", arr.len())]);
            Some(format!("{tag}\nSchema: {schema}\nFirst 2 items of {}:\n{}", arr.len(), take_chars(&sample_str, 1_400)))
        }
        Value::Object(map) => {
            let key_count = map.len();
            let schema_val = summarize_json_value(&Value::Object(map.clone()), 0);
            let schema = serde_json::to_string_pretty(&schema_val).ok()?;
            let preview_map: serde_json::Map<String, Value> =
                map.into_iter().take(2).collect();
            let preview = serde_json::to_string_pretty(&Value::Object(preview_map)).ok()?;
            let tag = make_fold_tag(total_lines, ref_id, &[format!("json_object({key_count} keys)")]);
            Some(format!("{tag}\nSchema:\n{}\nSample entries:\n{}", take_chars(&schema, 1_200), take_chars(&preview, 1_000)))
        }
        _ => None,
    }
}

fn try_fold_git_diff(lines: &[String], ref_id: Option<&str>, signals: &[String]) -> Option<String> {
    if !lines.iter().any(|line| line.starts_with("diff --git ")) {
        return None;
    }
    let mut kept = Vec::new();
    let mut hunk_lines = 0usize;
    let mut folded = 0usize;
    for line in lines {
        if line.starts_with("diff --git ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("@@ ")
        {
            kept.push(line.as_str());
            hunk_lines = 0;
        } else if hunk_lines < 6 {
            kept.push(line.as_str());
            hunk_lines += 1;
        } else {
            folded += 1;
        }
    }
    if folded == 0 {
        return None;
    }
    let head = kept.into_iter().take(90).collect::<Vec<_>>().join("\n");
    Some(format!("{head}\n{}", make_fold_tag(folded, ref_id, signals)))
}

fn try_fold_html(text: &str, ref_id: Option<&str>, signals: &[String]) -> Option<String> {
    static DETECT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static SCRIPT_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static TAG_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let is_html = DETECT_RE
        .get_or_init(|| Regex::new(r"(?i)<(?:!doctype\s+html|html|head|body|div|article)\b").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text));
    if !is_html {
        return None;
    }
    let no_scripts = SCRIPT_RE
        .get_or_init(|| {
            Regex::new(r"(?is)<script[^>]*>.*?</script>|<style[^>]*>.*?</style>|<noscript[^>]*>.*?</noscript>").ok()
        })
        .as_ref()
        .map_or_else(|| text.to_owned(), |re| re.replace_all(text, " ").into_owned());
    let no_tags = TAG_RE
        .get_or_init(|| Regex::new(r"<[^>]+>").ok())
        .as_ref()
        .map_or(no_scripts.clone(), |re| re.replace_all(&no_scripts, "\n").into_owned());
    let stripped: Vec<&str> = no_tags
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let head_len = stripped.len().min(30);
    let tail_start = stripped.len().saturating_sub(10).max(head_len);
    let folded = stripped.len().saturating_sub(head_len + (stripped.len() - tail_start));
    let mut parts: Vec<String> = stripped[..head_len].iter().map(|s| (*s).to_owned()).collect();
    parts.push(make_fold_tag(folded, ref_id, signals));
    parts.extend(stripped[tail_start..].iter().map(|s| (*s).to_owned()));
    Some(parts.join("\n"))
}

fn normalize_for_match(value: &str) -> String {
    value.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase()
}

fn is_workspace_stack_frame(line: &str, workspace_root: Option<&str>) -> bool {
    static FRAME_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static REL_RE: OnceLock<Option<Regex>> = OnceLock::new();
    if is_internal_frame(line) {
        return false;
    }
    let Some(cap) = FRAME_RE
        .get_or_init(|| {
            Regex::new(r"^\s*(?:at\s+.+?\((.+?):\d+:\d+\)|at\s+(.+?):\d+:\d+|❯\s+.+?\s+(.+?):\d+:\d+)").ok()
        })
        .as_ref()
        .and_then(|re| re.captures(line))
    else {
        return false;
    };
    let candidate = cap
        .get(1)
        .or_else(|| cap.get(2))
        .or_else(|| cap.get(3))
        .map(|m| m.as_str().trim())
        .unwrap_or("");
    let candidate = candidate
        .strip_prefix("file://")
        .or_else(|| candidate.strip_prefix("FILE://"))
        .unwrap_or(candidate);
    if candidate.is_empty() || is_internal_frame(candidate) {
        return false;
    }
    let norm_candidate = normalize_for_match(candidate);
    if let Some(root) = workspace_root {
        let norm_root = normalize_for_match(root);
        if norm_candidate == norm_root || norm_candidate.starts_with(&format!("{norm_root}/")) {
            return true;
        }
    }
    REL_RE
        .get_or_init(|| Regex::new(r"^(?:apps|packages|src|scripts|test|tests|core)/").ok())
        .as_ref()
        .is_some_and(|re| re.is_match(&norm_candidate))
}

fn fold_with_business_frames(
    lines: &[String],
    workspace_root: Option<&str>,
    exit_code: Option<i32>,
    ref_id: Option<&str>,
    signals: &[String],
    command: Option<&str>,
) -> String {
    static CMD_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static TEST_LINE_RE: OnceLock<Option<Regex>> = OnceLock::new();
    static SUMMARY_RE: OnceLock<Option<Regex>> = OnceLock::new();
    let has_failure = exit_code.is_some_and(|c| c != 0) || lines.iter().any(|l| is_error_line(l));
    let is_test_or_check = CMD_RE
        .get_or_init(|| {
            Regex::new(r"(?i)\b(?:vitest|jest|tsc|tsgo|oxlint|eslint|vp\s+test|vp\s+lint|typecheck|cargo\s+test|cargo\s+clippy)\b").ok()
        })
        .as_ref()
        .is_some_and(|re| re.is_match(command.unwrap_or("")))
        || TEST_LINE_RE
            .get_or_init(|| Regex::new(r"^(?:FAIL|PASS)\s|Test Files\s|error TS\d+:|Found \d+ warning|×\s").ok())
            .as_ref()
            .is_some_and(|re| lines.iter().any(|l| re.is_match(l.trim())));
    let mut keep = BTreeSet::new();
    let head_count = if is_test_or_check { 10 } else { 18 };
    for i in 0..head_count.min(lines.len()) {
        keep.insert(i);
    }
    for i in lines.len().saturating_sub(15)..lines.len() {
        keep.insert(i);
    }
    let summary_re = SUMMARY_RE
        .get_or_init(|| Regex::new(r"^(?:FAIL|Test Files|Tests|Found \d+|error TS\d+:)").ok());
    for (i, line) in lines.iter().enumerate() {
        if is_workspace_stack_frame(line, workspace_root) {
            keep.insert(i);
            if i > 0 { keep.insert(i - 1); }
            if i + 1 < lines.len() { keep.insert(i + 1); }
        } else if has_failure && is_error_line(line) {
            let end_excl = (i + 2).min(lines.len().saturating_sub(1)) + 1;
            for (idx, candidate) in lines
                .iter()
                .enumerate()
                .take(end_excl)
                .skip(i.saturating_sub(2))
            {
                if !is_internal_frame(candidate) {
                    keep.insert(idx);
                }
            }
        } else if is_test_or_check && summary_re.as_ref().is_some_and(|re| re.is_match(line.trim())) {
            keep.insert(i);
        }
    }
    emit_folded_business_lines(lines, &keep, ref_id, signals)
}

fn emit_folded_business_lines(
    lines: &[String],
    keep: &BTreeSet<usize>,
    ref_id: Option<&str>,
    signals: &[String],
) -> String {
    let mut out = Vec::new();
    let mut folded_total = 0usize;
    let mut internal_gap = 0usize;
    let mut normal_gap = 0usize;
    let flush_gap = |out: &mut Vec<String>,
                     folded_total: &mut usize,
                     internal_gap: &mut usize,
                     normal_gap: &mut usize| {
        if *internal_gap > 0 && *normal_gap == 0 {
            out.push(format!(
                "  [... {} internal/node_modules frames folded ...]",
                *internal_gap
            ));
        } else if *internal_gap + *normal_gap > 0 {
            out.push(make_fold_tag(*internal_gap + *normal_gap, ref_id, signals));
        }
        *folded_total += *internal_gap + *normal_gap;
        *internal_gap = 0;
        *normal_gap = 0;
    };
    for (i, line) in lines.iter().enumerate() {
        if keep.contains(&i) {
            flush_gap(&mut out, &mut folded_total, &mut internal_gap, &mut normal_gap);
            out.push(line.clone());
        } else if is_internal_frame(line) {
            internal_gap += 1;
        } else {
            normal_gap += 1;
        }
    }
    flush_gap(&mut out, &mut folded_total, &mut internal_gap, &mut normal_gap);
    if folded_total == 0 {
        return lines.join("\n");
    }
    if let Some(id) = ref_id {
        let needle = format!("#{id}");
        if !out.iter().any(|l| l.contains(&needle)) {
            out.push(make_fold_tag(folded_total, ref_id, signals));
        }
    }
    out.join("\n")
}

pub fn fold_tool_output(input: &FoldToolOutputInput<'_>) -> FoldToolOutputResult {
    let original_chars = input.text.chars().count();
    let threshold = input.threshold_chars.unwrap_or(DEFAULT_OUTPUT_DIET_THRESHOLD_CHARS);
    let cleaned = strip_ansi_and_progress(input.text);
    let raw_lines: Vec<&str> = cleaned.split('\n').collect();
    let deduped = deduplicate_consecutive_lines(&raw_lines);
    let normalized = deduped.join("\n");
    let signals = collect_signals(&deduped, input.exit_code);
    let norm_chars = normalized.chars().count();
    const LIMIT: usize = 8 * 1024;
    if norm_chars <= threshold && input.text.len() <= LIMIT && normalized.len() <= input.text.len()
        && norm_chars <= original_chars
    {
        let saved_chars = original_chars.saturating_sub(norm_chars);
        return FoldToolOutputResult {
            text: normalized,
            folded: saved_chars > 0,
            original_chars,
            folded_chars: norm_chars,
            saved_chars,
            estimated_tokens_saved: estimate_tokens(saved_chars),
            summary_signals: signals,
        };
    }
    let mut folded_text = try_fold_json(&normalized, input.ref_id)
        .or_else(|| try_fold_git_diff(&deduped, input.ref_id, &signals))
        .or_else(|| try_fold_html(&normalized, input.ref_id, &signals))
        .unwrap_or_else(|| {
            fold_with_business_frames(
                &deduped,
                input.workspace_root,
                input.exit_code,
                input.ref_id,
                &signals,
                input.command,
            )
        });
    let missing_ref = input.text.len() > LIMIT && input.ref_id
        .is_some_and(|id| !folded_text.contains(&format!("#{id}")));
    if missing_ref || folded_text.len() > LIMIT || folded_text.len() >= input.text.len()
        || folded_text.chars().count() >= original_chars
    {
        folded_text = if input.text.len() > LIMIT {
            let tag = make_fold_tag(raw_lines.len(), input.ref_id.filter(|id| id.len() < 256), &[]);
            let room = LIMIT.min(original_chars - 1).saturating_sub(tag.len() + 2) / 2;
            let head = cleaned.floor_char_boundary(room);
            let tail = cleaned.ceil_char_boundary(cleaned.len().saturating_sub(room)).max(head);
            format!("{}\n{tag}\n{}", &cleaned[..head], &cleaned[tail..])
        } else if normalized.len() < input.text.len() && norm_chars < original_chars {
            normalized
        } else {
            input.text.to_owned()
        };
    }
    let folded_chars = folded_text.chars().count();
    let saved_chars = original_chars.saturating_sub(folded_chars);
    FoldToolOutputResult {
        text: folded_text,
        folded: saved_chars > 0,
        original_chars,
        folded_chars,
        saved_chars,
        estimated_tokens_saved: estimate_tokens(saved_chars),
        summary_signals: signals,
    }
}

pub use crate::output_diet_store::{
    DEFAULT_EXPAND_MAX_CHARS, DEFAULT_MAX_THREAD_BYTES, DEFAULT_MAX_THREADS, ExpandCallerScope,
    ExpandRefInput, ExpandRefResult, MAX_EXPAND_MAX_CHARS, MAX_LINEAGE_HOPS,
    MIN_EXPAND_MAX_CHARS, OutputDietStore, StoreAndFoldInput, StoreAndFoldResult,
    ThreadDietSavings, can_read_owner_thread,
};
