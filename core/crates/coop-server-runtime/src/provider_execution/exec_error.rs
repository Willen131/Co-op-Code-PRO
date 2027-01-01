//! Structured provider execution errors, secret redaction, UTF-16 length capping, and cancellation.
use std::{fmt, future::Future};

use serde_json::Value;
use tokio::sync::watch;

use super::Job;
use crate::EffectExecutionContext;

pub(super) const AUTH_REQUIRED: &str = "ACP authentication required";
pub(super) const FALLBACK_FAILURE_MESSAGE: &str = "Provider execution failed";
pub(super) const MAX_FAILURE_UTF16_UNITS: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TimeoutKind {
    Idle,
    MaxDuration,
    Compaction,
}

impl TimeoutKind {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Idle => "Provider turn timed out due to inactivity",
            Self::MaxDuration => "Provider turn reached its maximum duration",
            Self::Compaction => "Context compaction timed out after 5 minutes",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProviderExecError {
    Interrupted,
    Timeout(TimeoutKind),
    Failed(String),
}

pub(super) type ExecResult<T = ()> = Result<T, ProviderExecError>;

impl ProviderExecError {
    pub(super) fn failed(message: impl Into<String>) -> Self {
        Self::Failed(sanitize_failure_message(&message.into()))
    }

    pub(super) fn is_interrupted(&self) -> bool {
        matches!(self, Self::Interrupted)
    }

    pub(super) fn is_timeout(&self) -> bool {
        matches!(self, Self::Timeout(_))
    }

    pub(super) fn is_auth_required(&self) -> bool {
        matches!(
            self,
            Self::Failed(msg)
                if msg == AUTH_REQUIRED || msg.starts_with("ACP authentication required:")
        )
    }

    pub(super) fn as_reason(&self) -> Option<&str> {
        match self {
            Self::Interrupted => None,
            Self::Timeout(kind) => Some(kind.message()),
            Self::Failed(msg) => Some(msg.as_str()),
        }
    }

    pub(super) fn with_stderr(self, stderr_tail: &str) -> Self {
        match self {
            Self::Interrupted => Self::Interrupted,
            Self::Timeout(kind) => {
                tracing::warn!(
                    ?kind,
                    stderr_bytes = stderr_tail.len(),
                    "Provider watchdog expired"
                );
                Self::Timeout(kind)
            }
            Self::Failed(msg) => {
                let tail = compact_stderr_tail(stderr_tail);
                if tail.is_empty() || msg.contains(&tail) {
                    Self::Failed(sanitize_failure_message(&msg))
                } else {
                    Self::Failed(sanitize_failure_message(&format!("{msg}: {tail}")))
                }
            }
        }
    }
}

impl fmt::Display for ProviderExecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interrupted => f.write_str("interrupted"),
            Self::Timeout(kind) => f.write_str(kind.message()),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ProviderExecError {}

impl From<&'static str> for ProviderExecError {
    fn from(value: &'static str) -> Self {
        if value == "interrupted" {
            Self::Interrupted
        } else {
            Self::failed(value)
        }
    }
}

impl From<String> for ProviderExecError {
    fn from(value: String) -> Self {
        if value == "interrupted" {
            Self::Interrupted
        } else {
            Self::failed(value)
        }
    }
}

pub(super) async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if rx.wait_for(|v| *v).await.is_err() {
        std::future::pending::<()>().await;
    }
}

pub(super) async fn cancellable<T>(
    job: &Job,
    ctx: &EffectExecutionContext,
    fut: impl Future<Output = ExecResult<T>>,
) -> ExecResult<T> {
    if *job.cancel.borrow() || ctx.is_cancelled() {
        return Err(ProviderExecError::Interrupted);
    }
    let mut user = job.cancel.subscribe();
    let mut worker = ctx.cancel_rx.clone();
    tokio::select! {
        biased;
        _ = wait_cancelled(&mut user) => Err(ProviderExecError::Interrupted),
        _ = wait_cancelled(&mut worker) => Err(ProviderExecError::Interrupted),
        res = fut => res,
    }
}

pub(super) fn extract_json_error(value: &Value) -> Option<String> {
    if let Some(s) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    let obj = value.as_object()?;
    let mut msg = None;
    for key in ["message", "errorMessage", "detail", "details", "reason", "error"] {
        if let Some(v) = obj.get(key) {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                msg = Some(s.to_owned());
                break;
            }
            if let Some(nested) = extract_json_error(v) {
                msg = Some(nested);
                break;
            }
        }
    }
    let data = obj.get("data").and_then(extract_json_error);
    match (msg, data) {
        (Some(m), Some(d)) if !m.contains(&d) => Some(format!("{m} ({d})")),
        (Some(m), _) => Some(m),
        (None, Some(d)) => Some(d),
        (None, None) => obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    }
}

fn is_word_boundary_before(input: &str, idx: usize) -> bool {
    idx == 0
        || !input[..idx]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric())
}

fn is_secret_char(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '"' | '\'' | ',' | ';' | ')' | ']' | '}' | '&' | '\r' | '\n')
}

fn consume_secret_value(rest: &str) -> usize {
    // Error messages pass through sanitization again when projected.
    if rest.starts_with("[REDACTED]") {
        return "[REDACTED]".len();
    }
    let mut chars = rest.char_indices();
    if let Some((_, q @ ('"' | '\''))) = chars.next() {
        for (idx, c) in chars {
            if c == q {
                return idx + c.len_utf8();
            }
        }
        return rest.len();
    }
    for (idx, c) in rest.char_indices() {
        if !is_secret_char(c) {
            return idx;
        }
    }
    rest.len()
}

fn starts_with_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    haystack
        .get(..needle.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(needle))
}

// Strip formatting before matching credentials, including escapes embedded in keys.
fn strip_terminal_controls(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        let control = match ch {
            '\x1b' => chars.next(),
            '\u{9b}' => Some('['),
            '\u{9d}' => Some(']'),
            '\n' | '\r' | '\t' => {
                out.push(ch);
                continue;
            }
            _ if ch.is_control() => continue,
            _ => {
                out.push(ch);
                continue;
            }
        };
        match control {
            Some('[') => {
                while chars.next_if(|c| (' '..='?').contains(c)).is_some() {}
                let _ = chars.next_if(|c| ('@'..='~').contains(c));
            }
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(c) = chars.next() {
                    if matches!(c, '\x07' | '\u{9c}')
                        || (c == '\x1b' && chars.next_if_eq(&'\\').is_some())
                    {
                        break;
                    }
                }
            }
            Some(' '..='/') => {
                while chars.next_if(|c| (' '..='/').contains(c)).is_some() {}
                let _ = chars.next_if(|c| ('0'..='~').contains(c));
            }
            _ => {}
        }
    }
    out
}

pub(super) fn redact_secrets(raw: &str) -> String {
    let clean = strip_terminal_controls(raw);
    let mut out = String::with_capacity(clean.len());
    let mut i = 0usize;
    while i < clean.len() {
        let rest = &clean[i..];
        let at_boundary = is_word_boundary_before(&clean, i);
        if at_boundary && starts_with_ignore_ascii_case(rest, "bearer ") {
            out.push_str("Bearer [REDACTED]");
            let mut j = "bearer ".len();
            while rest.get(j..).and_then(|s| s.chars().next()) == Some(' ') {
                j += 1;
            }
            j += consume_secret_value(&rest[j..]);
            i += j;
            continue;
        }
        if at_boundary
            && let Some(key) = ["api_key=", "apikey=", "api-key=", "token=", "password="]
                .into_iter()
                .find(|k| starts_with_ignore_ascii_case(rest, k))
        {
            out.push_str(&rest[..key.len()]);
            out.push_str("[REDACTED]");
            i += key.len() + consume_secret_value(&rest[key.len()..]);
            continue;
        }
        if at_boundary
            && let Some(prefix) = ["sk-", "ghp_", "AIza"]
                .into_iter()
                .find(|p| rest.starts_with(p))
            && rest
                .get(prefix.len()..)
                .and_then(|s| s.chars().next())
                .is_some_and(is_secret_char)
        {
            out.push_str("[REDACTED]");
            i += prefix.len() + consume_secret_value(&rest[prefix.len()..]);
            continue;
        }
        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn cap_utf16(input: &str, max_units: usize) -> String {
    let total: usize = input.chars().map(char::len_utf16).sum();
    if total <= max_units {
        return input.to_owned();
    }
    let budget = max_units.saturating_sub(3);
    let mut used = 0usize;
    let mut end = 0usize;
    for (idx, ch) in input.char_indices() {
        let u = ch.len_utf16();
        if used + u > budget {
            break;
        }
        used += u;
        end = idx + ch.len_utf8();
    }
    let trimmed = input[..end].trim_end();
    if trimmed.is_empty() {
        FALLBACK_FAILURE_MESSAGE.to_owned()
    } else {
        format!("{trimmed}...")
    }
}

pub(super) fn compact_stderr_tail(stderr: &str) -> String {
    // Truncation can otherwise remove the credential prefix before redaction.
    let clean = redact_secrets(stderr);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    const MAX_TAIL_BYTES: usize = 1_500;
    if trimmed.len() <= MAX_TAIL_BYTES {
        return trimmed.to_owned();
    }
    let mut start = trimmed.len() - MAX_TAIL_BYTES;
    while !trimmed.is_char_boundary(start) {
        start += 1;
    }
    trimmed[start..].trim_start().to_owned()
}

pub(super) fn sanitize_failure_message(raw: &str) -> String {
    let redacted = redact_secrets(raw);
    let trimmed = redacted.trim();
    if trimmed.is_empty() {
        return FALLBACK_FAILURE_MESSAGE.to_owned();
    }
    cap_utf16(trimmed, MAX_FAILURE_UTF16_UNITS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn watchdog_failures_never_include_diagnostics_from_the_child() {
        for kind in [
            TimeoutKind::Idle,
            TimeoutKind::MaxDuration,
            TimeoutKind::Compaction,
        ] {
            let error = ProviderExecError::Timeout(kind).with_stderr("old login failure");
            assert!(error.is_timeout());
            assert!(!error.is_interrupted());
            assert_eq!(error.as_reason(), Some(kind.message()));
            assert_eq!(error.to_string(), kind.message());
        }
    }

    #[test]
    fn escapes_cannot_hide_credentials_or_inject_osc_payloads() {
        let raw = concat!(
            "\x1b[?25l错误\x1b[38:2:1:2:3m\x1b[0m ",
            "\x1b]8;;https://hidden.invalid\x1b\\link\x1b]8;;\x07 ",
            "Bea\x1b[1mrer secret\x1b[0m token=\x1b[32mprivate ",
            "\u{9d}hidden\u{9c}\u{9b}0m🦀\x1b]unterminated"
        );
        let clean = sanitize_failure_message(raw);
        assert_eq!(clean, "错误 link Bearer [REDACTED] token=[REDACTED] 🦀");
        assert_eq!(sanitize_failure_message(&clean), clean);
        let tail = format!("password={} end", "x".repeat(2000));
        assert_eq!(compact_stderr_tail(&tail), "password=[REDACTED] end");
    }

    #[test]
    fn redacts_secrets_trims_and_caps_utf16_length() {
        let raw = "Auth failed: Bearer tok_12345 sk-proj-abc999 ghp_secret123 AIzaSyFakeKey \
                   url?api_key=my_api_key&token=\"tok_val\"&password='pw_val' task-runner ok";
        let clean = sanitize_failure_message(raw);
        for leaked in [
            "tok_12345",
            "sk-proj-abc999",
            "ghp_secret123",
            "AIzaSyFakeKey",
            "my_api_key",
            "tok_val",
            "pw_val",
        ] {
            assert!(!clean.contains(leaked), "leaked {leaked} in {clean}");
        }
        assert!(clean.contains("task-runner ok"));
        assert_eq!(sanitize_failure_message("   \n\t "), FALLBACK_FAILURE_MESSAGE);

        let emojis = "🚀".repeat(3_000); // 6000 UTF-16 code units
        let capped = sanitize_failure_message(&emojis);
        assert!(capped.encode_utf16().count() <= MAX_FAILURE_UTF16_UNITS);
        assert!(capped.ends_with("..."));
    }

    #[test]
    fn extracts_nested_json_errors_and_appends_stderr() {
        assert_eq!(
            extract_json_error(&json!({"code": -32000, "message": "model unsupported", "data": {"detail": "gpt-bad"}})).as_deref(),
            Some("model unsupported (gpt-bad)")
        );
        let err = ProviderExecError::failed("process exited")
            .with_stderr("fatal: Bearer secret_tok_99 invalid flag");
        assert!(!err.to_string().contains("secret_tok_99"));
        assert!(err.to_string().contains("invalid flag"));
        assert_eq!(
            ProviderExecError::Interrupted.with_stderr("ignored"),
            ProviderExecError::Interrupted
        );
    }
}
