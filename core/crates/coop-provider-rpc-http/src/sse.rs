//! @layer L2
//! @purpose Shared incremental SSE frame decoder, UTF-8 Basic auth encoder, and JSON helpers
//! @invariants Zero unwrap/expect; handles LF/CRLF, multi-line data, comments, and EOF flush
//! @public-surface SseFrame, SseDecoder, encode_basic_auth, percent_encode_segment, path_to_file_url

use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use coop_provider_core::{DiagnosticLogLevel, ProviderAdapterEvent};
use serde_json::{Map, Value};

/// Decoded Server-Sent Events frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub id: Option<String>,
    pub data: String,
    pub retry_ms: Option<u64>,
}

const MAX_RETAINED_BUFFER_CAPACITY: usize = 64 * 1024;

#[derive(Debug, Default)]
struct SseFrameBuilder {
    event: Option<String>,
    id: Option<String>,
    retry_ms: Option<u64>,
    data_buf: String,
    has_data: bool,
}

impl SseFrameBuilder {
    fn process_line(&mut self, line: &str) -> Option<SseFrame> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, raw_value) = match line.split_once(':') {
            Some((field, rest)) => (field, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(raw_value.to_owned()),
            "data" => {
                if self.has_data {
                    self.data_buf.push('\n');
                } else {
                    self.has_data = true;
                }
                self.data_buf.push_str(raw_value);
            }
            "id" if !raw_value.contains('\0') => {
                self.id = Some(raw_value.to_owned());
            }
            "retry" if !raw_value.is_empty() && raw_value.bytes().all(|b| b.is_ascii_digit()) => {
                self.retry_ms = raw_value.parse::<u64>().ok();
            }
            _ => {}
        }
        None
    }

    fn dispatch(&mut self) -> Option<SseFrame> {
        let has_data = self.has_data;
        let event = self.event.take();
        let id = self.id.take();
        let retry_ms = self.retry_ms.take();
        self.has_data = false;

        if !has_data {
            self.data_buf.clear();
            return None;
        }
        let data = if self.data_buf.capacity() > MAX_RETAINED_BUFFER_CAPACITY {
            std::mem::take(&mut self.data_buf)
        } else {
            let owned = self.data_buf.clone();
            self.data_buf.clear();
            owned
        };
        Some(SseFrame {
            event,
            id,
            data,
            retry_ms,
        })
    }
}

/// Incremental line-oriented SSE decoder accepting arbitrary UTF-8 chunks in O(N) time.
#[derive(Debug, Default)]
pub struct SseDecoder {
    line_buffer: String,
    builder: SseFrameBuilder,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a text chunk and returns every complete SSE frame decoded so far.
    pub fn push(&mut self, chunk: &str) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        self.line_buffer.push_str(chunk);

        let mut cursor = 0usize;
        while let Some(rel_nl) = self.line_buffer[cursor..].find('\n') {
            let nl = cursor + rel_nl;
            let raw_line = &self.line_buffer[cursor..nl];
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if let Some(frame) = self.builder.process_line(line) {
                frames.push(frame);
            }
            cursor = nl + 1;
        }
        if cursor > 0 {
            if cursor >= self.line_buffer.len() {
                self.line_buffer.clear();
                if self.line_buffer.capacity() > MAX_RETAINED_BUFFER_CAPACITY * 4 {
                    self.line_buffer.shrink_to(MAX_RETAINED_BUFFER_CAPACITY);
                }
            } else {
                self.line_buffer.drain(..cursor);
            }
        }
        frames
    }

    /// Flushes any trailing line and pending event at EOF.
    pub fn finish(&mut self) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        if !self.line_buffer.is_empty() {
            let line = self
                .line_buffer
                .strip_suffix('\r')
                .unwrap_or(&self.line_buffer);
            if let Some(frame) = self.builder.process_line(line) {
                frames.push(frame);
            }
            self.line_buffer.clear();
        }
        if let Some(frame) = self.builder.dispatch() {
            frames.push(frame);
        }
        frames
    }
}

/// Encodes HTTP Basic credentials using UTF-8 (matching OpenCode's UTF-8 requirement).
pub fn encode_basic_auth(username: &str, password: &str) -> String {
    let raw = format!("{username}:{password}");
    format!("Basic {}", BASE64_STANDARD.encode(raw.as_bytes()))
}

/// Percent-encodes a single URL path segment (RFC 3986 unreserved characters kept raw).
pub fn percent_encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

const fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

/// Converts a filesystem path into a percent-encoded RFC 8089 `file://` URL.
pub fn path_to_file_url(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return encode_unc_file_url(unc);
    } else if let Some(verbatim) = raw.strip_prefix(r"\\?\") {
        verbatim
    } else if let Some(unc) = raw.strip_prefix(r"\\") {
        return encode_unc_file_url(unc);
    } else {
        raw.as_ref()
    };

    let normalized = stripped.replace('\\', "/");
    let mut out = String::from("file://");
    if !normalized.starts_with('/') {
        out.push('/');
    }
    let bytes = normalized.as_bytes();
    let mut start = 0usize;
    // Preserve Windows drive prefix like `C:` unencoded.
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        out.push(bytes[0] as char);
        out.push(':');
        start = 2;
    } else if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        out.push('/');
        out.push(bytes[1] as char);
        out.push(':');
        start = 3;
    }
    encode_url_path_tail(&normalized[start..], &mut out);
    out
}

fn encode_unc_file_url(unc_body: &str) -> String {
    let normalized = unc_body.replace('\\', "/");
    let (host, rest) = match normalized.split_once('/') {
        Some((h, r)) => (h, r),
        None => (normalized.as_str(), ""),
    };
    let mut out = String::from("file://");
    out.push_str(host);
    if !rest.is_empty() {
        out.push('/');
        encode_url_path_tail(rest, &mut out);
    }
    out
}

fn encode_url_path_tail(tail: &str, out: &mut String) {
    for (idx, seg) in tail.split('/').enumerate() {
        if idx > 0 {
            out.push('/');
        }
        out.push_str(&percent_encode_segment(seg));
    }
}

pub(crate) fn append_query_string(url: &mut String, query: &[(String, String)]) {
    if query.is_empty() {
        return;
    }
    let mut sep = if url.contains('?') { '&' } else { '?' };
    for (k, v) in query {
        url.push(sep);
        sep = '&';
        url.push_str(&percent_encode_segment(k));
        url.push('=');
        url.push_str(&percent_encode_segment(v));
    }
}

pub(crate) fn json_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key).and_then(Value::as_str)
}

pub(crate) fn json_non_empty_str<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    json_str(obj, key).filter(|s| !s.trim().is_empty())
}

pub(crate) fn make_diagnostic(
    driver: &str,
    level: DiagnosticLogLevel,
    message: impl Into<String>,
    frame: Option<Value>,
) -> ProviderAdapterEvent {
    ProviderAdapterEvent::DiagnosticLog {
        driver: driver.to_owned(),
        level,
        message: message.into(),
        frame,
        extra: Map::new(),
    }
}

pub(crate) fn make_extra_with_event(event_type: &str, raw: &Value) -> Map<String, Value> {
    let mut extra = Map::new();
    extra.insert("nativeEventType".to_owned(), Value::String(event_type.to_owned()));
    extra.insert("raw".to_owned(), raw.clone());
    extra
}
