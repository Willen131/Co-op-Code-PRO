//! Read-only sandbox guard: shell command segmentation, allowlist/blocklist,
//! 16-hop symlink path normalization, attachment-dir glob guard, and tool-request classification.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::SandboxError;

pub const MAX_SYMLINK_HOPS: usize = 16;

pub const SAFE_READ_UTILITIES: &[&str] = &[
    "ls",
    "dir",
    "get-childitem",
    "gci",
    "cat",
    "get-content",
    "gc",
    "head",
    "tail",
    "wc",
    "pwd",
    "get-location",
    "gl",
    "select-string",
    "sls",
    "select-object",
    "measure-object",
    "grep",
    "egrep",
    "fgrep",
    "stat",
    "file",
    "which",
    "where",
];

pub const WRITE_OR_SHELL_BLOCKLIST: &[&str] = &[
    "set-content",
    "out-file",
    "add-content",
    "clear-content",
    "new-item",
    "remove-item",
    "copy-item",
    "move-item",
    "rename-item",
    "rm",
    "del",
    "erase",
    "rmdir",
    "rd",
    "ri",
    "mi",
    "cpi",
    "ni",
    "sc",
    "ac",
    "clc",
    "mv",
    "cp",
    "touch",
    "mkdir",
    "md",
    "chmod",
    "chown",
    "tee",
    "truncate",
    "dd",
    "sed",
    "perl",
    "npm",
    "pnpm",
    "yarn",
    "npx",
    "pnpx",
    "node",
    "python",
    "python3",
    "bash",
    "sh",
    "pwsh",
    "powershell",
    "cmd",
    "invoke-expression",
    "iex",
    "eval",
];

pub const PURE_READ_TOOL_NAMES: &[&str] = &[
    "read",
    "skill",
    "read_file",
    "view_file",
    "glob",
    "grep",
    "file_search",
    "web_search",
    "websearch",
    "web_fetch",
    "webfetch",
    "coop_web_fetch",
    "list_dir",
    "ls",
];

const PATH_INPUT_KEYS: &[&str] = &[
    "file_path",
    "path",
    "filePath",
    "pattern",
    "dir",
    "directory",
    "target",
    "cwd",
    "glob",
];

const SEARCH_COMMANDS_WITH_PATTERN_FIRST: &[&str] = &[
    "rg",
    "ripgrep",
    "grep",
    "egrep",
    "fgrep",
    "select-string",
    "sls",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolRequestKind {
    FileRead,
    FileChange,
    Command,
    #[serde(rename = "user_input")]
    UserInput,
    #[serde(rename = "auth_refresh")]
    AuthRefresh,
    Other(String),
}

impl ToolRequestKind {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "file-read" => Self::FileRead,
            "file-change" => Self::FileChange,
            "command" => Self::Command,
            "user_input" => Self::UserInput,
            "auth_refresh" => Self::AuthRefresh,
            other => Self::Other(other.to_owned()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReadOnlyToolRequestCheckInput {
    pub kind: String,
    pub command: Option<String>,
    pub prompt: Option<String>,
    pub tool_name: Option<String>,
    pub target_paths: Vec<String>,
    pub attachments_dir: Option<String>,
    pub allowed_attachment_paths: Option<HashSet<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct ReadOnlyGuard {
    attachments_dir: Option<String>,
    allowed_attachment_paths: HashSet<String>,
}

impl ReadOnlyGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_attachments(
        attachments_dir: impl Into<String>,
        allowed_attachment_paths: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            attachments_dir: Some(attachments_dir.into()),
            allowed_attachment_paths: allowed_attachment_paths.into_iter().collect(),
        }
    }

    pub fn is_path_blocked(&self, target_path: &str) -> bool {
        is_blocked_read_only_path_access(
            target_path,
            self.attachments_dir.as_deref(),
            Some(&self.allowed_attachment_paths),
        )
    }

    pub fn is_command_blocked(&self, command: &str) -> bool {
        is_blocked_read_only_command(
            command,
            self.attachments_dir.as_deref(),
            Some(&self.allowed_attachment_paths),
        )
    }

    pub fn check_tool_request(&self, input: &ReadOnlyToolRequestCheckInput) -> Result<(), SandboxError> {
        let mut merged = input.clone();
        if merged.attachments_dir.is_none() {
            merged.attachments_dir = self.attachments_dir.clone();
        }
        if merged.allowed_attachment_paths.is_none() && !self.allowed_attachment_paths.is_empty() {
            merged.allowed_attachment_paths = Some(self.allowed_attachment_paths.clone());
        }
        if is_blocked_read_only_tool_request(&merged) {
            if let Some(cmd) = merged.command.or(merged.prompt) {
                return Err(SandboxError::DeniedCommand {
                    command: cmd,
                    reason: String::from("blocked by read-only guard"),
                });
            }
            let denied = merged
                .target_paths
                .into_iter()
                .next()
                .or(merged.tool_name)
                .unwrap_or(merged.kind);
            return Err(SandboxError::DeniedPath { path: denied });
        }
        Ok(())
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Replaces `\b[12]>&[12]\b` with `" "` matching `ReadOnlyGuard.ts:116`.
fn strip_fd_redirects(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 4 <= bytes.len()
            && matches!(bytes[i], b'1' | b'2')
            && bytes[i + 1] == b'>'
            && bytes[i + 2] == b'&'
            && matches!(bytes[i + 3], b'1' | b'2')
            && (i == 0 || !is_word_byte(bytes[i - 1]))
            && (i + 4 == bytes.len() || !is_word_byte(bytes[i + 4]))
        {
            out.push(' ');
            i += 4;
            continue;
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

pub fn parse_command_segments(raw: &str) -> Option<Vec<Vec<String>>> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains(['\r', '\n', '`'])
        || trimmed.contains("$(")
        || trimmed.contains("${")
    {
        return None;
    }
    let normalized = strip_fd_redirects(trimmed);
    let chars: Vec<char> = normalized.chars().collect();
    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut current_segment: Vec<String> = Vec::new();
    let mut current_token = String::new();
    let mut quote: Option<char> = None;

    let flush_token = |tok: &mut String, seg: &mut Vec<String>| {
        if !tok.is_empty() {
            seg.push(std::mem::take(tok));
        }
    };

    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(q) = quote {
            if ch == '\\' && q == '"' && index + 1 < chars.len() {
                let next_ch = chars[index + 1];
                if next_ch == '"' || next_ch == '\\' {
                    current_token.push(next_ch);
                    index += 2;
                    continue;
                }
            }
            if ch == q {
                quote = None;
            } else {
                current_token.push(ch);
            }
            index += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            index += 1;
            continue;
        }
        if matches!(ch, '>' | '<' | '(' | ')') {
            return None;
        }
        if ch == ';' {
            flush_token(&mut current_token, &mut current_segment);
            if current_segment.is_empty() {
                return None;
            }
            segments.push(std::mem::take(&mut current_segment));
            index += 1;
            continue;
        }
        if ch == '|' || ch == '&' {
            let next = chars.get(index + 1).copied();
            if ch == '&' && next != Some('&') {
                return None;
            }
            if next == Some(ch) {
                index += 1;
            }
            flush_token(&mut current_token, &mut current_segment);
            if current_segment.is_empty() {
                return None;
            }
            segments.push(std::mem::take(&mut current_segment));
            index += 1;
            continue;
        }
        if ch.is_whitespace() {
            flush_token(&mut current_token, &mut current_segment);
            index += 1;
            continue;
        }
        current_token.push(ch);
        index += 1;
    }

    if quote.is_some() {
        return None;
    }
    flush_token(&mut current_token, &mut current_segment);
    if current_segment.is_empty() {
        return None;
    }
    segments.push(current_segment);
    Some(segments)
}

pub fn is_allowed_segment(tokens: &[String]) -> bool {
    let Some(first) = tokens.first() else {
        return false;
    };
    let head_lower = first.to_ascii_lowercase();
    let head = head_lower.strip_suffix(".exe").unwrap_or(&head_lower);
    let args = &tokens[1..];
    if WRITE_OR_SHELL_BLOCKLIST.contains(&head) {
        return false;
    }
    match head {
        "git" => {
            let mut idx = 0;
            while idx < args.len() && (args[idx] == "--no-pager" || args[idx] == "-p") {
                idx += 1;
            }
            let Some(sub_raw) = args.get(idx) else {
                return false;
            };
            let sub = sub_raw.to_ascii_lowercase();
            let rest = &args[idx + 1..];
            if sub == "branch" {
                return rest.len() == 1 && rest[0] == "--show-current";
            }
            if matches!(sub.as_str(), "status" | "diff" | "log" | "show" | "rev-parse") {
                return !rest.iter().any(|arg| {
                    arg == "-o" || arg.starts_with("--output") || arg == "--ext-diff"
                });
            }
            false
        }
        "rg" | "ripgrep" => !args.iter().any(|arg| arg == "--pre" || arg.starts_with("--pre=")),
        "vp" => match args.first().map(String::as_str) {
            Some("check" | "typecheck") => !args.iter().any(|a| a == "--fix" || a == "--write"),
            Some("run") => args.get(1).map(String::as_str) == Some("typecheck"),
            Some("test") if args.get(1).map(String::as_str) == Some("run") => {
                !args.iter().any(|a| a == "-u" || a == "--update")
            }
            _ => false,
        },
        "vpr" => {
            matches!(args.first().map(String::as_str), Some("typecheck" | "check"))
                && !args.iter().any(|a| a == "--fix")
        }
        "cargo" => match args.first().map(String::as_str) {
            Some("test" | "check") => true,
            Some("fmt") => args.iter().any(|a| a == "--check"),
            _ => false,
        },
        _ => SAFE_READ_UTILITIES.contains(&head),
    }
}

#[path = "readonly_guard_norm.rs"]
mod norm;
pub use norm::{is_path_inside_dir, normalize_path_for_guard};



#[path = "readonly_guard_paths.rs"]
mod paths;

pub use paths::{
    expand_home_prefix, extract_candidate_paths_from_tool_input, is_blocked_read_only_path_access,
};

pub(crate) fn is_blocked_read_only_command(
    cmd: &str,
    attachments_dir: Option<&str>,
    allowed_attachment_paths: Option<&HashSet<String>>,
) -> bool {
    let Some(segments) = parse_command_segments(cmd) else {
        return true;
    };
    if segments.is_empty() || !segments.iter().all(|seg| is_allowed_segment(seg)) {
        return true;
    }
    let trimmed_attachments = attachments_dir.map(str::trim).unwrap_or("");
    if trimmed_attachments.is_empty() {
        return false;
    }
    segments.iter().any(|tokens| {
        paths::is_blocked_command_segment_attachment_access(
            tokens,
            trimmed_attachments,
            allowed_attachment_paths,
        )
    })
}

pub fn is_allowed_read_only_shell_command(cmd: &str) -> bool {
    parse_command_segments(cmd)
        .is_some_and(|segments| !segments.is_empty() && segments.iter().all(|s| is_allowed_segment(s)))
}

pub fn is_blocked_read_only_tool_request(input: &ReadOnlyToolRequestCheckInput) -> bool {
    if !input.target_paths.is_empty()
        && let Some(attachments_dir) = input.attachments_dir.as_deref()
    {
        for target_path in &input.target_paths {
            if is_blocked_read_only_path_access(
                target_path,
                Some(attachments_dir),
                input.allowed_attachment_paths.as_ref(),
            ) {
                return true;
            }
        }
    }
    match ToolRequestKind::parse(&input.kind) {
        ToolRequestKind::FileRead | ToolRequestKind::UserInput | ToolRequestKind::AuthRefresh => {
            false
        }
        ToolRequestKind::FileChange => true,
        ToolRequestKind::Command => {
            let candidate = input
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    input
                        .prompt
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("");
            candidate.is_empty()
                || is_blocked_read_only_command(
                    candidate,
                    input.attachments_dir.as_deref(),
                    input.allowed_attachment_paths.as_ref(),
                )
        }
        ToolRequestKind::Other(_) => {
            let normalized_tool = input
                .tool_name
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if PURE_READ_TOOL_NAMES.contains(&normalized_tool.as_str()) {
                return false;
            }
            if let Some(cmd) = input
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return is_blocked_read_only_command(
                    cmd,
                    input.attachments_dir.as_deref(),
                    input.allowed_attachment_paths.as_ref(),
                );
            }
            true
        }
    }
}
