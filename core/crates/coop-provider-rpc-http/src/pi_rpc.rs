//! Pi `--mode rpc` launch builder, `coop-N` JSONL codec, contentIndex streaming, and `PiProviderDriver`
//! Strips inherited `*_MCP_(URL|BEARER_TOKEN)` env; preserves empty string vs `cancelled: true`

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use coop_provider_core::ResolvedAttachment;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::sse::json_str;

pub const PI_DRIVER_KIND: &str = "pi";
pub const DEFAULT_PI_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub const COOP_CODE_MCP_URL_ENV: &str = "COOP_CODE_MCP_URL";
pub const COOP_CODE_MCP_BEARER_ENV: &str = "COOP_CODE_MCP_BEARER_TOKEN";
pub const COOP_CODE_PI_RUNTIME_MODE_ENV: &str = "COOP_CODE_PI_RUNTIME_MODE";
pub const COOP_CODE_PI_MCP_EXTENSION_PATH_ENV: &str = "COOP_CODE_PI_MCP_EXTENSION_PATH";
pub const PI_ERROR_DETAIL_MAX_CHARS: usize = 200;
/// Default max Pi JSONL record size matching `rpc.ts` (`8 Mi` overhead + bounded image budget).
pub const DEFAULT_MAX_PI_RECORD_CHARS: usize = 16 * 1024 * 1024;

const RESERVED_PI_LAUNCH_ARGS: &[&str] = &[
    "--continue",
    "-c",
    "--export",
    "--fork",
    "--help",
    "-h",
    "--list-models",
    "--mode",
    "--no-session",
    "--print",
    "-p",
    "--resume",
    "-r",
    "--session",
    "--session-id",
    "--version",
    "-v",
];

const PI_ARGS_WITH_VALUES: &[&str] = &[
    "--api-key",
    "--append-system-prompt",
    "--exclude-tools",
    "-xt",
    "--extension",
    "-e",
    "--model",
    "--models",
    "--name",
    "-n",
    "--prompt-template",
    "--provider",
    "--mode",
    "--session",
    "--session-id",
    "--export",
    "--session-dir",
    "--skill",
    "--system-prompt",
    "--theme",
    "--thinking",
    "--tools",
    "-t",
    "--tui-mode",
    "--use-theme",
];

const TOOL_SELECTION_ARGS: &[&str] = &[
    "--tools",
    "-t",
    "--exclude-tools",
    "-xt",
    "--no-tools",
    "-nt",
    "--no-builtin-tools",
    "-nbt",
];

/// MCP session credentials injected into a Pi RPC child process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiMcpSessionConfig {
    pub endpoint: String,
    pub authorization_header: String,
}

/// Input parameters for `build_pi_rpc_launch`.
#[derive(Debug, Clone, Default)]
pub struct PiRpcLaunchConfig {
    pub binary_path: String,
    pub launch_args: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub mcp_session: Option<PiMcpSessionConfig>,
    pub extension_path: Option<String>,
    pub session_path: Option<String>,
    pub ephemeral: bool,
    pub short_lived: bool,
    pub disable_extensions: bool,
    pub disable_tools: bool,
    pub runtime_mode: Option<String>,
}

/// Computed argv and sanitized environment for spawning `pi --mode rpc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiRpcLaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

fn is_mcp_session_env(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.ends_with("_MCP_URL") || upper.ends_with("_MCP_BEARER_TOKEN")
}

fn bearer_token_from_header(header: &str) -> String {
    let trimmed = header.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
        trimmed[7..].trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn filter_launch_args(
    args: &[String],
    strip_extensions: bool,
    strip_tools: bool,
) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        let flag = arg.split('=').next().unwrap_or(arg.as_str());
        let takes_separate_value = !arg.contains('=') && PI_ARGS_WITH_VALUES.contains(&flag);
        let skip = RESERVED_PI_LAUNCH_ARGS.contains(&flag)
            || (strip_extensions && matches!(flag, "--extension" | "-e"))
            || (strip_tools && TOOL_SELECTION_ARGS.contains(&flag));
        if skip {
            i += if takes_separate_value && i + 1 < args.len() {
                2
            } else {
                1
            };
            continue;
        }
        out.push(arg.clone());
        if takes_separate_value && i + 1 < args.len() {
            out.push(args[i + 1].clone());
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

fn has_explicit_extension(args: &[String], path: &str) -> bool {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if (arg == "--extension" || arg == "-e") && i + 1 < args.len() {
            if args[i + 1] == path {
                return true;
            }
            i += 2;
            continue;
        }
        if let Some(val) = arg
            .strip_prefix("--extension=")
            .or_else(|| arg.strip_prefix("-e="))
            && val == path
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Builds argv and sanitized environment for `pi --mode rpc`, matching `buildPiRpcLaunch`.
pub fn build_pi_rpc_launch(config: &PiRpcLaunchConfig) -> PiRpcLaunchSpec {
    let has_coop_extension = !config.disable_extensions && config.extension_path.is_some();
    let has_coop_mcp = has_coop_extension && config.mcp_session.is_some();
    let filtered = filter_launch_args(
        &config.launch_args,
        config.disable_extensions,
        config.disable_tools,
    );

    let mut args = vec!["--mode".to_owned(), "rpc".to_owned()];
    if config.ephemeral {
        args.push("--no-session".to_owned());
    } else if let Some(session_path) = &config.session_path {
        args.push("--session".to_owned());
        args.push(session_path.clone());
    }
    args.extend(filtered);
    if config.short_lived && !args.iter().any(|a| a == "--offline") {
        args.push("--offline".to_owned());
    }
    // Restrictions follow user launch args so user flags cannot re-enable tools/extensions.
    if config.disable_extensions {
        args.push("--no-extensions".to_owned());
    }
    if config.disable_tools {
        args.push("--no-tools".to_owned());
    }
    if has_coop_extension
        && let Some(ext_path) = &config.extension_path
        && !has_explicit_extension(&args, ext_path)
    {
        args.push("--extension".to_owned());
        args.push(ext_path.clone());
    }

    let mut env = BTreeMap::new();
    for (k, v) in &config.environment {
        if !is_mcp_session_env(k) && k != COOP_CODE_PI_MCP_EXTENSION_PATH_ENV {
            env.insert(k.clone(), v.clone());
        }
    }
    if has_coop_extension && let Some(ext_path) = &config.extension_path {
        env.insert(COOP_CODE_PI_MCP_EXTENSION_PATH_ENV.to_owned(), ext_path.clone());
    }
    if has_coop_extension && let Some(mode) = &config.runtime_mode {
        let normalized = if mode == "auto" {
            "approval-required"
        } else {
            mode.as_str()
        };
        env.insert(COOP_CODE_PI_RUNTIME_MODE_ENV.to_owned(), normalized.to_owned());
    }
    if has_coop_mcp && let Some(mcp) = &config.mcp_session {
        env.insert(COOP_CODE_MCP_URL_ENV.to_owned(), mcp.endpoint.clone());
        env.insert(
            COOP_CODE_MCP_BEARER_ENV.to_owned(),
            bearer_token_from_header(&mcp.authorization_header),
        );
    }

    PiRpcLaunchSpec {
        program: config.binary_path.clone(),
        args,
        env,
    }
}

/// Output of feeding a chunk into `JsonlFramer`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FramerOutput {
    pub lines: Vec<String>,
    pub dropped_lengths: Vec<usize>,
}

/// LF-delimited JSONL framer enforcing `max_chars` and dropping oversized records.
#[derive(Debug)]
pub struct JsonlFramer {
    buffer: String,
    dropping: bool,
    max_chars: usize,
}

impl Default for JsonlFramer {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_PI_RECORD_CHARS)
    }
}

impl JsonlFramer {
    pub fn new(max_chars: usize) -> Self {
        Self {
            buffer: String::new(),
            dropping: false,
            max_chars,
        }
    }

    pub fn push(&mut self, chunk: &str) -> FramerOutput {
        let mut out = FramerOutput::default();
        let mut start = 0;
        while start < chunk.len() {
            let newline = chunk[start..].find('\n').map(|rel| start + rel);
            let end = newline.unwrap_or(chunk.len());
            if !self.dropping {
                let next_len = self.buffer.len() + (end - start);
                if next_len > self.max_chars {
                    out.dropped_lengths.push(next_len);
                    self.buffer.clear();
                    self.dropping = true;
                } else {
                    self.buffer.push_str(&chunk[start..end]);
                }
            }
            let Some(nl) = newline else {
                break;
            };
            if !self.dropping && !self.buffer.is_empty() {
                if self.buffer.ends_with('\r') {
                    self.buffer.pop();
                }
                out.lines.push(std::mem::take(&mut self.buffer));
            } else {
                self.buffer.clear();
            }
            self.dropping = false;
            start = nl + 1;
        }
        out
    }

    /// Flushes any trailing unterminated record at EOF.
    pub fn flush_eof(&mut self) -> FramerOutput {
        self.push("\n")
    }
}

/// Summarizes a Pi RPC error payload to at most `PI_ERROR_DETAIL_MAX_CHARS`.
pub fn summarize_pi_error(error: Option<&Value>) -> String {
    let raw = match error {
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_else(|_| "unknown error".to_owned()),
        None => "unknown error".to_owned(),
    };
    let mut chars = raw.chars();
    let collected: String = chars.by_ref().take(PI_ERROR_DETAIL_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

/// Result of routing one inbound Pi RPC line through `PiRpcCodec`.
#[derive(Debug, Clone, PartialEq)]
pub enum PiInboundOutcome {
    Response {
        id: String,
        command: String,
        result: Result<Value, String>,
    },
    Event(Value),
    DroppedNonJson,
}

/// Stateful `coop-N` request/response correlation codec for Pi `--mode rpc`.
#[derive(Debug, Default)]
pub struct PiRpcCodec {
    next_id: u64,
    pending: HashMap<String, String>,
}

impl PiRpcCodec {
    pub fn new() -> Self {
        Self::default()
    }

    /// Encodes a request with the next monotonic `"coop-N"` ID and tracks it as pending.
    pub fn encode_request(&mut self, command_type: &str, mut fields: Map<String, Value>) -> (String, Value) {
        let id = format!("coop-{}", self.next_id);
        self.next_id += 1;
        fields.insert("id".to_owned(), Value::String(id.clone()));
        fields.insert("type".to_owned(), Value::String(command_type.to_owned()));
        self.pending.insert(id.clone(), command_type.to_owned());
        (id, Value::Object(fields))
    }

    /// Encodes a Pi `compact` RPC request with optional custom compaction instructions.
    pub fn encode_compact_request(&mut self, instructions: Option<&str>) -> (String, Value) {
        self.encode_request("compact", build_pi_compact_fields(instructions))
    }

    /// Encodes a Pi `get_entries` RPC request (optionally scoped after `since`) for rollback/fork inspection.
    pub fn encode_get_entries_request(&mut self, since: Option<&str>) -> (String, Value) {
        let mut fields = Map::new();
        if let Some(cursor) = since.map(str::trim).filter(|s| !s.is_empty()) {
            fields.insert("since".to_owned(), Value::String(cursor.to_owned()));
        }
        self.encode_request("get_entries", fields)
    }

    /// Encodes a Pi `fork` RPC request branching the session at `entry_id`.
    pub fn encode_fork_request(&mut self, entry_id: &str) -> (String, Value) {
        let mut fields = Map::new();
        fields.insert("entryId".to_owned(), Value::String(entry_id.to_owned()));
        self.encode_request("fork", fields)
    }

    /// Encodes a Pi `get_state` RPC request used after `fork` to read the new `sessionFile`.
    pub fn encode_get_state_request(&mut self) -> (String, Value) {
        self.encode_request("get_state", Map::new())
    }

    /// Returns the number of currently awaited requests.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Clears and returns all pending `(id, command)` pairs on disconnect or EOF.
    pub fn fail_all_pending(&mut self, reason: &str) -> Vec<PiInboundOutcome> {
        self.pending
            .drain()
            .map(|(id, command)| PiInboundOutcome::Response {
                id,
                command,
                result: Err(reason.to_owned()),
            })
            .collect()
    }

    /// Routes one JSONL line: matching pending responses consume it; everything else is an event.
    pub fn handle_inbound_line(&mut self, line: &str) -> PiInboundOutcome {
        let Ok(parsed) = serde_json::from_str::<Value>(line) else {
            return PiInboundOutcome::DroppedNonJson;
        };
        self.handle_inbound(parsed)
    }

    pub fn handle_inbound(&mut self, parsed: Value) -> PiInboundOutcome {
        if !parsed.is_object() {
            return PiInboundOutcome::DroppedNonJson;
        }
        if json_str(&parsed, "type") == Some("response")
            && let Some(id) = json_str(&parsed, "id")
            && let Some(pending_cmd) = self.pending.remove(id)
        {
            let command = pending_cmd;
            if parsed.get("command").is_some_and(|cmd| cmd.as_str() != Some(command.as_str())) {
                return PiInboundOutcome::Response {
                    id: id.to_owned(), command, result: Err("Pi response command mismatch".into()),
                };
            }
            let result = if parsed.get("success").and_then(Value::as_bool) == Some(true) {
                Ok(parsed.get("data").cloned().unwrap_or(Value::Null))
            } else {
                Err(summarize_pi_error(parsed.get("error")))
            };
            return PiInboundOutcome::Response {
                id: id.to_owned(),
                command,
                result,
            };
        }
        PiInboundOutcome::Event(parsed)
    }
}

/// Reply payload for a Pi `extension_ui_request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PiUiReply {
    Confirm(bool),
    /// Preserves empty string `""` distinctly from `Cancelled`.
    Value(String),
    Cancelled,
}

/// Builds parameter fields for Pi's `prompt` RPC command with bounded native image payloads.
/// Unsupported, missing, or oversized images are omitted safely (path references remain in `message`).
pub fn build_pi_prompt_fields(
    message: &str,
    attachments: &[ResolvedAttachment],
) -> Map<String, Value> {
    const MAX_SINGLE_IMAGE_BYTES: u64 = 4 * 1024 * 1024;
    const MAX_TOTAL_IMAGE_BYTES: usize = 4_500_000;
    let mut fields = Map::new();
    fields.insert("message".to_owned(), Value::String(message.to_owned()));
    let mut images = Vec::new();
    let mut total_bytes = 0usize;
    for att in attachments {
        if att.kind != "image" {
            continue;
        }
        let mime = att
            .mime_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !matches!(
            mime.as_str(),
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        ) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&att.path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SINGLE_IMAGE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&att.path) else {
            continue;
        };
        if bytes.is_empty() || total_bytes.saturating_add(bytes.len()) > MAX_TOTAL_IMAGE_BYTES {
            continue;
        }
        total_bytes = total_bytes.saturating_add(bytes.len());
        images.push(json!({
            "type": "image",
            "data": BASE64_STANDARD.encode(&bytes),
            "mimeType": mime,
        }));
    }
    if !images.is_empty() {
        fields.insert("images".to_owned(), Value::Array(images));
    }
    fields
}

/// Builds the parameter map for Pi's `compact` RPC command, omitting blank instructions.
pub fn build_pi_compact_fields(instructions: Option<&str>) -> Map<String, Value> {
    let mut fields = Map::new();
    if let Some(custom) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
        fields.insert(
            "customInstructions".to_owned(),
            Value::String(custom.to_owned()),
        );
    }
    fields
}

/// Builds an unnumbered `compact` RPC frame with optional `customInstructions`.
pub fn build_pi_compact_request(instructions: Option<&str>) -> Value {
    let mut fields = build_pi_compact_fields(instructions);
    fields.insert("type".to_owned(), Value::String("compact".to_owned()));
    Value::Object(fields)
}

/// Builds an unnumbered `get_entries` RPC frame for session history inspection / rollback.
pub fn build_pi_get_entries_request(since: Option<&str>) -> Value {
    let mut fields = Map::new();
    fields.insert("type".to_owned(), Value::String("get_entries".to_owned()));
    if let Some(cursor) = since.map(str::trim).filter(|s| !s.is_empty()) {
        fields.insert("since".to_owned(), Value::String(cursor.to_owned()));
    }
    Value::Object(fields)
}

/// Builds an unnumbered `fork` RPC frame targeting `entry_id` for session rollback.
pub fn build_pi_fork_request(entry_id: &str) -> Value {
    json!({
        "type": "fork",
        "entryId": entry_id,
    })
}

/// Returns `true` if a Pi `fork` response reports that an extension cancelled the fork.
pub fn is_pi_fork_cancelled(response_data: &Value) -> bool {
    response_data.get("cancelled").and_then(Value::as_bool) == Some(true)
}

/// Extracts the active `sessionFile` path returned by Pi's `get_state` response.
pub fn extract_pi_session_file(state_data: &Value) -> Option<&str> {
    json_str(state_data, "sessionFile").filter(|s| !s.trim().is_empty())
}

/// Builds an `extension_ui_response` directly from a raw `extension_ui_request` frame.
pub fn build_extension_ui_response_for_request(
    request: &Value,
    reply: &PiUiReply,
) -> Option<Value> {
    if json_str(request, "type") != Some("extension_ui_request") {
        return None;
    }
    let request_id = json_str(request, "id").filter(|s| !s.trim().is_empty())?;
    Some(build_extension_ui_response(request_id, reply))
}

/// Builds an `extension_ui_response` frame preserving empty string vs `cancelled: true`.
pub fn build_extension_ui_response(request_id: &str, reply: &PiUiReply) -> Value {
    match reply {
        PiUiReply::Confirm(confirmed) => json!({
            "type": "extension_ui_response",
            "id": request_id,
            "confirmed": confirmed,
        }),
        PiUiReply::Value(value) => json!({
            "type": "extension_ui_response",
            "id": request_id,
            "value": value,
        }),
        PiUiReply::Cancelled => json!({
            "type": "extension_ui_response",
            "id": request_id,
            "cancelled": true,
        }),
    }
}
