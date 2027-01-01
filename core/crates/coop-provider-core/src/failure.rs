//! Prefer structured error signals. Only inspect known error envelopes, never tool payloads.
use crate::{
    ProviderFailure, ProviderFailureClass as Class, SubagentRunStatus,
    is_explicit_quota_or_billing_failure,
};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

static HTTP: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
    r#"(?i)(?:^|http(?:/[\d.]+)?\s+|status(?:[_ ]?code)?["']?\s*[:= ]\s*["']?|api error:\s*)(401|402|403|429)\b"#).ok()
});
static RESET: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)\breset_?at["']?\s*[:=]\s*["']?([0-9TtZz.+:-]+)"#).ok());
static ISO: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
    r"^\d{4}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12]\d|3[01])T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)$").ok()
});

fn reset_time(value: &str) -> Option<String> {
    if ISO.as_ref()?.is_match(value) {
        return Some(value.to_owned());
    }
    let millis = match value.len() {
        10 => value.parse::<u64>().ok()?.checked_mul(1000)?,
        13 => value.parse().ok()?,
        _ => return None,
    };
    let mut days = millis / 86_400_000;
    let mut year = 1970;
    let months = loop {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let len = if leap { 366 } else { 365 };
        if days < len {
            break [
                31,
                if leap { 29 } else { 28 },
                31,
                30,
                31,
                30,
                31,
                31,
                30,
                31,
                30,
                31,
            ];
        }
        days -= len;
        year += 1;
    };
    let mut month = 1;
    for len in months {
        if days < len {
            break;
        }
        days -= len;
        month += 1;
    }
    Some(format!(
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        days + 1,
        millis / 3600000 % 24,
        millis / 60000 % 60,
        millis / 1000 % 60,
        millis % 1000
    ))
}

fn scalar(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.contains(char::is_control))
        .map(str::to_owned)
        .or_else(|| v.as_i64().map(|n| n.to_string()))
}

impl ProviderFailure {
    pub fn from_error(raw: &Value, message: impl Into<String>) -> Self {
        Self {
            class: Class::ProviderError,
            message: message.into(),
            code: None,
            retryable: None,
            reset_at: None,
        }
        .classify(raw)
    }

    pub fn classify(mut self, raw: &Value) -> Self {
        let mut status = None;
        let mut quota = false;
        let mut denied = false;
        let mut transport = false;
        let mut stack = vec![raw];
        for _ in 0..32 {
            let Some(v) = stack.pop() else {
                break;
            };
            for key in [
                "api_error_status",
                "httpStatusCode",
                "httpStatus",
                "http_status_code",
                "statusCode",
                "status_code",
                "http_status",
                "status",
                "code",
            ] {
                if let Some(n) = scalar(&v[key])
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|n| (400..600).contains(n))
                {
                    status.get_or_insert(n);
                }
            }
            for key in ["code", "name", "codexErrorInfo", "class", "type"] {
                if let Some(code) = scalar(&v[key]) {
                    if key != "type" && key != "class" {
                        self.code.get_or_insert_with(|| code.clone());
                    }
                    match code.to_ascii_lowercase().replace(['_', '-'], "").as_str() {
                        "usagelimit" | "usagelimitexceeded" | "ratelimit" | "ratelimiterror"
                        | "ratelimitexceeded" | "quotaexceeded" | "insufficientquota" => {
                            quota = true
                        }
                        "permissionerror"
                        | "permissiondenied"
                        | "authenticationerror"
                        | "unauthorized"
                        | "forbidden"
                        | "invalidapikey" => denied = true,
                        _ => {}
                    }
                }
            }
            for key in ["resetAt", "reset_at", "resetsAt", "resets_at"] {
                if let Some(at) = scalar(&v[key]).and_then(|s| reset_time(&s)) {
                    self.reset_at.get_or_insert(at);
                }
            }
            for key in ["retryable", "isRetryable", "is_retryable"] {
                if let Some(retry) = v[key].as_bool() {
                    self.retryable = Some(retry);
                }
            }
            for key in [
                "data",
                "error",
                "details",
                "failure",
                "codexErrorInfo",
                "responseTooManyFailedAttempts",
                "responseStreamDisconnected",
                "responseStreamConnectionFailed",
                "httpConnectionFailed",
                "usageLimitExceeded",
                "rateLimitExceeded",
            ] {
                if let Some(inner) = v.get(key) {
                    if matches!(
                        key,
                        "responseStreamDisconnected"
                            | "responseStreamConnectionFailed"
                            | "httpConnectionFailed"
                    ) && inner.is_object()
                        && inner["httpStatusCode"].is_null()
                    {
                        transport = true;
                        self.code.get_or_insert_with(|| key.to_owned());
                    }
                    if key == "responseTooManyFailedAttempts" && inner["httpStatusCode"] == 429 {
                        self.code.get_or_insert_with(|| key.to_owned());
                    }
                    if matches!(key, "usageLimitExceeded" | "rateLimitExceeded") {
                        quota = true;
                        self.code.get_or_insert_with(|| key.to_owned());
                    }
                    if inner.is_object() {
                        stack.push(inner);
                    }
                }
            }
            if let Some(errors) = v["errors"].as_array() {
                stack.extend(errors.iter().take(4));
            }
        }
        let status = status
            .or_else(|| {
                self.code
                    .as_deref()?
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (400..600).contains(n))
            })
            .or_else(|| {
                HTTP.as_ref()?
                    .captures(&self.message)?
                    .get(1)?
                    .as_str()
                    .parse()
                    .ok()
            });
        if let Some(n) = status {
            self.code.get_or_insert_with(|| n.to_string());
        }
        let lower = self.message.to_ascii_lowercase();
        if matches!(status, Some(401 | 403))
            || denied
            || self.class == Class::PermissionError
            || lower.contains("401 unauthorized")
            || lower.contains("403 forbidden")
            || lower.starts_with("acp authentication required")
        {
            self.class = Class::PermissionError;
            self.retryable = Some(false);
            self.reset_at = None;
        } else if matches!(status, Some(402 | 429))
            || quota
            || lower.contains("quota limit exceeded")
            || lower.contains("quota exceeded")
            || lower.contains("too many requests")
            || is_explicit_quota_or_billing_failure(Some(&self), SubagentRunStatus::Failed)
        {
            self.class = Class::UsageLimit;
            self.retryable.get_or_insert(status != Some(402));
            if self.reset_at.is_none() {
                self.reset_at = RESET
                    .as_ref()
                    .and_then(|re| reset_time(re.captures(&self.message)?.get(1)?.as_str()));
            }
        } else if let Some(n) = status {
            self.retryable.get_or_insert(n >= 500 || n == 408);
        } else if transport {
            self.class = Class::TransportError;
            self.retryable.get_or_insert(true);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preserves_nested_retry_and_converts_epoch_reset() {
        for raw in [
            json!({"error":{"data":{"statusCode":"429","resetAt":1700000000,"isRetryable":false}}}),
            json!({"codexErrorInfo":{"usageLimitExceeded":{"reset_at":1700000000000_i64,"retryable":false}}}),
        ] {
            let f = ProviderFailure::from_error(&raw, "busy");
            assert_eq!(f.class, Class::UsageLimit);
            assert_eq!(f.retryable, Some(false));
            assert_eq!(f.reset_at.as_deref(), Some("2023-11-14T22:13:20.000Z"));
        }
    }
    #[test]
    fn authentication_precedes_quota_and_is_not_retryable() {
        for status in [401, 403] {
            let f = ProviderFailure::from_error(
                &json!({"error":{"status":status,"retryable":true}}),
                "rate limit exceeded",
            );
            assert_eq!(f.class, Class::PermissionError);
            assert_eq!(f.retryable, Some(false));
        }
        let f = ProviderFailure::from_error(&Value::Null, "HTTP 429 resetAt=2026-01-01T00:00:00Z");
        assert_eq!(f.reset_at.as_deref(), Some("2026-01-01T00:00:00Z"));
        assert_eq!(f.retryable, Some(true));
    }
}
