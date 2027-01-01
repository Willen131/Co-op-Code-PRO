//! Keep bounded external MCP call diagnostics and probe OAuth discovery.
//! Never retain values outside fixed enums, counts, exit codes, or verified thread IDs, nor follow probe redirects.

use super::ResultValue;
use crate::{GatewayError, TailscaleStatus, TailscaleStderrDiagnostic as Diagnostic};
use coop_mcp::{McpError, McpOAuthUrls};
use parking_lot::Mutex;
use reqwest::{Client, StatusCode, header::WWW_AUTHENTICATE, redirect::Policy};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiToolCallLogEntry {
    id: u64,
    timestamp_ms: u128,
    tool_name: String,
    outcome: &'static str,
    duration_ms: u128,
    response_bytes: usize,
    truncated: bool,
    summary: String,
}

#[derive(Default)]
struct History {
    serial: u64,
    entries: VecDeque<GeminiToolCallLogEntry>,
}

#[derive(Default)]
pub struct ExternalMcpTelemetry(Mutex<History>);

fn is_valid_thread_id(id: &str) -> bool {
    id.strip_prefix("thread_").is_some_and(|suffix| {
        suffix.len() == 24 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

fn valid_thread_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| is_valid_thread_id(id))
}

fn is_safe_base_token(token: &str) -> bool {
    matches!(
        token,
        "list" | "search" | "read" | "batch"
            | "run" | "poll" | "kill" | "expand"
            | "start" | "progress" | "checkpoint" | "rollback" | "complete" | "fail"
            | "accept" | "acceptForSession" | "acceptAlways" | "decline" | "cancel"
            | "answers"
    ) || token
        .strip_prefix("files=")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn result_file_count(structured: &Value) -> Option<u64> {
    for key in ["fileCount", "filesTotal", "changedFiles", "applied"] {
        if let Some(count) = structured.get(key).and_then(Value::as_u64) {
            return Some(count);
        }
        if let Some(items) = structured.get(key).and_then(Value::as_array) {
            return u64::try_from(items.len()).ok();
        }
    }
    structured
        .get("files")
        .and_then(Value::as_array)
        .and_then(|items| u64::try_from(items.len()).ok())
}

pub(super) fn summary(args: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(
        mode @ ("list" | "search" | "read" | "batch" | "run" | "poll" | "kill" | "expand"),
    ) = args["mode"].as_str()
    {
        parts.push(mode.to_owned());
    }
    if let Some(
        action @ ("start" | "progress" | "checkpoint" | "rollback" | "complete" | "fail"),
    ) = args["action"].as_str()
    {
        parts.push(action.to_owned());
    }
    if let Some(
        decision @ ("accept" | "acceptForSession" | "acceptAlways" | "decline" | "cancel"),
    ) = args["decision"].as_str()
    {
        parts.push(decision.to_owned());
    } else if args.get("answers").is_some_and(Value::is_object) {
        parts.push("answers".to_owned());
    }
    if let Some(ops) = args.get("operations").and_then(Value::as_array)
        && !ops.is_empty()
    {
        parts.push(format!("files={}", ops.len()));
    }
    if let Some(id) = valid_thread_id(&args["threadId"]) {
        parts.push(id.to_owned());
    }
    parts.join(" ")
}

fn merge_summary(name: &str, base: &str, structured: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut thread_id: Option<String> = None;
    let mut has_files = false;
    let result_files = result_file_count(structured);
    for token in base.split_whitespace() {
        if is_valid_thread_id(token) {
            thread_id = Some(token.to_owned());
        } else if is_safe_base_token(token) {
            if token.starts_with("files=") {
                if result_files.is_some() {
                    continue;
                }
                has_files = true;
            }
            if !parts.iter().any(|p| p == token) {
                parts.push(token.to_owned());
            }
        }
    }
    let exit_code = structured["exitCode"].as_i64();
    if let Some(status) = structured["status"].as_str() {
        let keep = match status {
            "approval_pending" | "timed_out" => true,
            "killed" => !parts.iter().any(|p| p == "kill"),
            "running" => name == "coop_direct_exec" && exit_code.is_none(),
            _ => false,
        };
        if keep && !parts.iter().any(|p| p == status) {
            parts.push(status.to_owned());
        }
    }
    if !has_files
        && let Some(count) = result_files
    {
        parts.push(format!("files={count}"));
    }
    if let Some(code) = exit_code {
        parts.push(format!("exit={code}"));
    }
    if let Some(id) = valid_thread_id(&structured["threadId"]) {
        thread_id = Some(id.to_owned());
    }
    if let Some(id) = thread_id {
        parts.push(id);
    }
    parts.join(" ")
}

impl ExternalMcpTelemetry {
    pub(super) fn record(
        &self,
        name: &str,
        summary: String,
        duration: Duration,
        result: &ResultValue,
    ) {
        let (outcome, response_bytes, truncated) = match result {
            Ok(value) => (
                "ok",
                value.to_string().len(),
                value["structuredContent"]["truncated"] == true,
            ),
            Err(McpError::Unauthorized { .. } | McpError::Forbidden { .. }) => ("denied", 0, false),
            Err(McpError::InvalidRequest { .. }) => ("invalid", 0, false),
            Err(_) => ("error", 0, false),
        };
        let (summary, response_bytes) = match result {
            Ok(value) => (
                merge_summary(name, &summary, &value["structuredContent"]),
                response_bytes,
            ),
            Err(error) => {
                let size =
                    json!({"isError":true,"content":[{"type":"text","text":error.to_string()}]})
                        .to_string()
                        .len();
                (outcome.to_owned(), size)
            }
        };
        let mut history = self.0.lock();
        history.serial = history.serial.saturating_add(1);
        let id = history.serial;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        if history.entries.len() == 10 {
            history.entries.pop_back();
        }
        history.entries.push_front(GeminiToolCallLogEntry {
            id,
            timestamp_ms: timestamp,
            tool_name: name.to_owned(),
            outcome,
            duration_ms: duration.as_millis(),
            response_bytes,
            truncated,
            summary,
        });
    }

    pub(super) fn logs(&self) -> Value {
        json!(self.0.lock().entries)
    }

    pub(super) fn clear(&self) {
        self.0.lock().entries.clear();
    }
}

#[derive(serde::Serialize)]
pub(super) struct Checks {
    pub listener: &'static str,
    pub tailscale: &'static str,
    pub funnel: &'static str,
    pub https: &'static str,
    pub workspace: &'static str,
}

impl Default for Checks {
    fn default() -> Self {
        Self {
            listener: "unchecked",
            tailscale: "unchecked",
            funnel: "unchecked",
            https: "unchecked",
            workspace: "unchecked",
        }
    }
}

pub(super) fn diagnostic(error: &GatewayError) -> &'static str {
    if let GatewayError::Tailscale { diagnostic, .. } = error {
        match diagnostic {
            Diagnostic::NotInstalled => "notInstalled",
            Diagnostic::NotRunning => "offline",
            Diagnostic::HttpsNotEnabled => "https",
            Diagnostic::ServeConflict => "portInUse",
            _ => "failed",
        }
    } else {
        "failed"
    }
}

impl Checks {
    pub(super) fn update_tailscale(
        &mut self,
        status: Result<TailscaleStatus, GatewayError>,
    ) -> Option<String> {
        self.https = "unchecked";
        self.funnel = "unchecked";
        let status = match status {
            Ok(status) => status,
            Err(error) => {
                self.tailscale = diagnostic(&error);
                return None;
            }
        };
        let dns = status.dns_name.filter(|name| valid_dns_name(name));
        self.tailscale = if !status.running {
            "offline"
        } else if !status.magic_dns_enabled || dns.is_none() {
            "magicDns"
        } else if !status.https_capable {
            "https"
        } else {
            "ready"
        };
        dns
    }
}

fn valid_dns_name(host: &str) -> bool {
    let Some(prefix) = host.strip_suffix(".ts.net") else {
        return false;
    };
    let mut labels = prefix.split('.');
    labels.clone().count() == 2
        && labels.all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn client() -> Result<Client, reqwest::Error> {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
}

pub(super) async fn listener_ready(port: u16) -> bool {
    let urls = McpOAuthUrls::from_origin(format!("http://127.0.0.1:{port}"));
    let Ok(client) = client() else {
        return false;
    };
    let Ok(response) = client
        .post(urls.resource.as_str())
        .json(&json!({}))
        .send()
        .await
    else {
        return false;
    };
    let challenge = format!(
        "Bearer resource_metadata=\"{}\"",
        urls.resource_metadata_url()
    );
    response.status() == StatusCode::UNAUTHORIZED
        && response
            .headers()
            .get(WWW_AUTHENTICATE)
            .is_some_and(|v| v.as_bytes() == challenge.as_bytes())
}

// A probe from this host cannot establish reachability from Google's network.
pub(super) async fn https_ready(host: &str, port: u16) -> bool {
    if !valid_dns_name(host) || !matches!(port, 8443 | 10000) {
        return false;
    }
    let urls = McpOAuthUrls::from_origin(format!("https://{host}:{port}"));
    let Ok(client) = client() else {
        return false;
    };
    let Ok(mut response) = client.get(urls.resource_metadata_url()).send().await else {
        return false;
    };
    if response.status() != StatusCode::OK {
        return false;
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= 16 * 1024 => {
                bytes.extend_from_slice(&chunk)
            }
            Ok(None) => break,
            _ => return false,
        }
    }
    valid_metadata(&urls, &bytes)
}

fn valid_metadata(urls: &McpOAuthUrls, bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(bytes).is_ok_and(|metadata| {
        metadata["resource"] == urls.resource
            && metadata["authorization_servers"] == json!([urls.issuer])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_is_bound_to_the_selected_public_origin() -> Result<(), serde_json::Error> {
        let urls = McpOAuthUrls::from_origin("https://device.tail.ts.net:8443");
        let other = McpOAuthUrls::from_origin("https://device.tail.ts.net:10000");
        let mut data = serde_json::to_value(urls.protected_resource_metadata())?;
        assert!(valid_metadata(&urls, &serde_json::to_vec(&data)?));
        data["authorization_servers"] = json!([other.issuer]);
        assert!(!valid_metadata(&urls, &serde_json::to_vec(&data)?));
        assert!(!valid_metadata(&other, &serde_json::to_vec(&data)?));
        Ok(())
    }

    #[test]
    fn failures_keep_only_the_outcome() {
        let log = ExternalMcpTelemetry::default();
        for (error, outcome) in [
            (
                McpError::Forbidden {
                    reason: "secret".into(),
                },
                "denied",
            ),
            (
                McpError::InvalidRequest {
                    reason: "secret".into(),
                },
                "invalid",
            ),
            (
                McpError::Bridge {
                    message: "secret".into(),
                },
                "error",
            ),
        ] {
            log.record(
                "coop_watch_thread",
                String::new(),
                Duration::ZERO,
                &Err(error),
            );
            let entries = log.logs();
            assert_eq!(entries[0]["outcome"], outcome);
            assert!(!json!(entries).to_string().contains("secret"));
        }
    }

    #[test]
    fn only_device_and_tailnet_labels_are_accepted() {
        assert!(valid_dns_name("dev-1.my-net.ts.net"));
        for host in [
            "a.ts.net",
            "a.b.c.ts.net",
            "-a.b.ts.net",
            "a.b-.ts.net",
            "a.b.ts.net:8443",
            "evil.com/a.b.ts.net",
            "evil@a.b.ts.net",
            "a..ts.net",
        ] {
            assert!(!valid_dns_name(host));
        }
    }

    #[test]
    fn history_is_bounded_redacted_and_newest_first() {
        let log = ExternalMcpTelemetry::default();
        let args = json!({"mode":"read","path":"secret","runtimeMode":"secret","prompt":"secret"});
        for _ in 0..11 {
            log.record(
                "coop_read_workspace",
                summary(&args),
                Duration::ZERO,
                &Ok(json!({
                    "structuredContent":{"truncated":true,"text":"secret"}
                })),
            );
        }
        let entries = log.logs();
        assert_eq!(entries.as_array().map(Vec::len), Some(10));
        assert_eq!(entries[0]["id"], 11);
        assert_eq!(entries[9]["id"], 2);
        assert_eq!(entries[0]["summary"], "read");
        assert_eq!(entries[0]["truncated"], true);
        assert!(!json!(entries).to_string().contains("secret"));
        log.clear();
        assert_eq!(log.logs(), json!([]));
    }

    #[test]
    fn summary_keeps_only_fixed_enums_file_counts_and_valid_threads() {
        let tid = "thread_0123456789abcdef01234567";
        for action in ["start", "progress", "checkpoint", "rollback", "complete", "fail"] {
            let s = summary(&json!({
                "action": action, "threadId": tid, "workspacePath": "C:\\secret\\repo",
                "title": "secret-title", "prompt": "secret-prompt", "message": "secret-msg",
                "checkpointId": "secret-cp", "summary": "secret-summary",
                "plan": [{"step": "secret-step", "status": "in_progress", "subtitle": "secret-sub"}]
            }));
            assert_eq!(s, format!("{action} {tid}"));
            assert!(!s.contains("secret"));
        }
        let edit = summary(&json!({
            "threadId": tid, "autoCheckpoint": true,
            "verify": {"command": "secret-cmd", "args": ["secret-arg"], "cwd": "secret-dir"},
            "operations": [
                {"op": "write", "path": "src/secret.rs", "content": "let secret = 1;"},
                {"op": "patch", "path": "src/a.rs", "oldText": "secret_old", "newText": "secret_new"},
                {"op": "move", "path": "src/a.rs", "to": "src/secret_b.rs"},
                {"op": "delete", "path": "src/secret_c.rs"}
            ]
        }));
        assert_eq!(edit, format!("files=4 {tid}"));
        for mode in ["run", "poll", "kill", "expand"] {
            let exec = summary(&json!({
                "mode": mode, "threadId": tid, "command": "cat /etc/secret",
                "commandId": "cmd-secret", "dietRef": "ref_secret", "grep": "secret"
            }));
            assert_eq!(exec, format!("{mode} {tid}"));
        }
        let batch = summary(&json!({
            "mode": "batch", "projectId": "proj_secret",
            "requests": [
                {"mode": "read", "path": "src/secret.rs"},
                {"mode": "search", "query": "secret-needle"}
            ]
        }));
        assert_eq!(batch, "batch");
        assert_eq!(summary(&json!({"query": "secret", "tasks": [{"prompt": "secret"}]})), "");
        for decision in ["accept", "acceptForSession", "acceptAlways", "decline", "cancel"] {
            let resolved = summary(&json!({
                "threadId": tid, "requestId": "req-secret", "decision": decision
            }));
            assert_eq!(resolved, format!("{decision} {tid}"));
        }
        let answered = summary(&json!({
            "threadId": tid, "requestId": "req-secret", "answers": {"q1": "secret-answer"}
        }));
        assert_eq!(answered, format!("answers {tid}"));
        for bad in [
            "thread_short", "thread_zzzzzzzzzzzzzzzzzzzzzzzz",
            "thread_0123456789abcdef012345678", "thread_0123456789abcdef01234567/secret",
            "secret_0123456789abcdef01234567",
        ] {
            assert_eq!(summary(&json!({"threadId": bad})), "");
        }
    }

    #[test]
    fn direct_records_keep_exit_code_file_count_and_redact_payloads() {
        let log = ExternalMcpTelemetry::default();
        let tid = "thread_abcdef0123456789abcdef01";
        let cases = [
            (
                "coop_direct_session",
                summary(&json!({"action": "start", "workspacePath": "/secret/path", "prompt": "secret"})),
                json!({"structuredContent": {"threadId": tid, "workspaceRoot": "/secret/path"}}),
                format!("start {tid}"),
            ),
            (
                "coop_direct_edit",
                summary(&json!({"threadId": tid, "operations": [{"op": "write", "path": "secret.rs", "content": "secret"}]})),
                json!({"structuredContent": {"status": "approval_pending", "requestId": "direct-approval:secret", "threadId": tid}}),
                format!("files=1 approval_pending {tid}"),
            ),
            (
                "coop_direct_edit",
                summary(&json!({"threadId": tid, "operations": [{"op": "patch", "path": "secret.rs", "oldText": "a", "newText": "b"}, {"op": "patch", "path": "secret.rs", "oldText": "b", "newText": "c"}]})),
                json!({"structuredContent": {"threadId": tid, "files": ["secret.rs"]}}),
                format!("files=1 {tid}"),
            ),
            (
                "coop_direct_exec",
                summary(&json!({"mode": "run", "threadId": tid, "command": "echo secret"})),
                json!({"structuredContent": {"threadId": tid, "status": "completed", "exitCode": 0, "stdout": "secret"}}),
                format!("run exit=0 {tid}"),
            ),
            (
                "coop_direct_exec",
                summary(&json!({"mode": "poll", "threadId": tid, "commandId": "cmd-secret"})),
                json!({"structuredContent": {"threadId": tid, "status": "running", "stdout": "secret"}}),
                format!("poll running {tid}"),
            ),
            (
                "coop_direct_exec",
                summary(&json!({"mode": "run", "threadId": tid, "command": "false secret"})),
                json!({"structuredContent": {"threadId": tid, "status": "failed", "exitCode": -1, "stderr": "secret"}}),
                format!("run exit=-1 {tid}"),
            ),
            (
                "coop_direct_exec",
                summary(&json!({"mode": "expand", "threadId": tid, "dietRef": "ref_secret", "grep": "secret"})),
                json!({"structuredContent": {"threadId": tid, "text": "secret-expanded"}}),
                format!("expand {tid}"),
            ),
            (
                "coop_read_workspace",
                summary(&json!({"mode": "batch", "projectId": "proj_secret", "requests": [{"mode": "read", "path": "secret.rs"}]})),
                json!({"structuredContent": {"mode": "batch", "results": [{"text": "secret"}]}}),
                "batch".to_owned(),
            ),
            (
                "coop_read_thread",
                "untrusted-secret /secret/path".to_owned(),
                json!({"structuredContent": {"threadId": "thread_nothex0123456789abcdef", "status": "secret", "text": "secret"}}),
                String::new(),
            ),
        ];
        for (tool, base, payload, expected) in cases {
            log.record(tool, base, Duration::ZERO, &Ok(payload));
            let entries = log.logs();
            assert_eq!(entries[0]["summary"], expected);
            assert!(!entries.to_string().contains("secret"));
        }
    }
}
