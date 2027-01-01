//! OpenCode 2.x shared server env/password, SSE liveness, REST routes, and unreadable fallback
//! Strips legacy `OPENCODE_SERVER_PASSWORD`; preserves active turn state on schema mismatch

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::RpcHttpProviderError;
use crate::sse::{append_query_string, encode_basic_auth, json_non_empty_str, json_str};

pub const OPENCODE_PASSWORD_ENV: &str = "OPENCODE_PASSWORD";
pub const OPENCODE_LEGACY_PASSWORD_ENV: &str = "OPENCODE_SERVER_PASSWORD";
pub const OPENCODE_USERNAME: &str = "opencode";
pub const OPENCODE_V2_INFO_TIMEOUT: Duration = Duration::from_secs(5);
// A quiet SSE connection is normal during long tools. Let the turn watchdog
// classify inactivity first and retain a transport bound for standalone reads.
pub const OPENCODE_V2_SILENT_STREAM_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);
pub const OPENCODE_V2_SUBSCRIPTION_TIMEOUT: Duration = Duration::from_secs(10);
pub const OPENCODE_V2_SILENT_STREAM_MESSAGE: &str = "The OpenCode server stopped sending events.";

pub const OPENCODE_V2_EXECUTION_ENDS: [&str; 3] = [
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
];

/// Encodes 32 random bytes as URL-safe unpadded base64 for `OPENCODE_PASSWORD`.
pub fn encode_opencode2_password(bytes: &[u8; 32]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Generates a 32-byte cryptographically random `OPENCODE_PASSWORD` via OS entropy.
pub fn generate_opencode2_password() -> Result<String, RpcHttpProviderError> {
    let mut bytes = [0u8; 32];
    fill_os_random(&mut bytes)?;
    Ok(encode_opencode2_password(&bytes))
}

#[cfg(unix)]
fn fill_os_random(buf: &mut [u8]) -> Result<(), RpcHttpProviderError> {
    use std::io::Read as _;
    let mut file = std::fs::File::open("/dev/urandom").map_err(|err| {
        RpcHttpProviderError::Transport {
            endpoint: "opencode-v2-password".to_owned(),
            reason: format!("failed opening /dev/urandom: {err}"),
        }
    })?;
    file.read_exact(buf)
        .map_err(|err| RpcHttpProviderError::Transport {
            endpoint: "opencode-v2-password".to_owned(),
            reason: format!("failed reading OS entropy: {err}"),
        })
}

#[cfg(windows)]
fn fill_os_random(buf: &mut [u8]) -> Result<(), RpcHttpProviderError> {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(
            h_algorithm: *mut core::ffi::c_void,
            pb_buffer: *mut u8,
            cb_buffer: u32,
            dw_flags: u32,
        ) -> i32;
    }
    let len = u32::try_from(buf.len()).map_err(|err| RpcHttpProviderError::Transport {
        endpoint: "opencode-v2-password".to_owned(),
        reason: format!("entropy buffer too large: {err}"),
    })?;
    // SAFETY: `buf` is valid writable memory of `len` bytes and null algorithm uses system RNG.
    let status = unsafe {
        BCryptGenRandom(
            core::ptr::null_mut(),
            buf.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(RpcHttpProviderError::Transport {
            endpoint: "opencode-v2-password".to_owned(),
            reason: format!("BCryptGenRandom failed with NTSTATUS 0x{status:08x}"),
        });
    }
    Ok(())
}

/// Builds the environment for an owned OpenCode 2.x server, stripping legacy 1.x password env.
pub fn build_v2_server_env(
    base_env: &BTreeMap<String, String>,
    password: &str,
) -> BTreeMap<String, String> {
    let mut env = base_env.clone();
    env.remove(OPENCODE_LEGACY_PASSWORD_ENV);
    env.insert(OPENCODE_PASSWORD_ENV.to_owned(), password.to_owned());
    env
}

/// Encodes Basic auth header for OpenCode 2.x (`opencode:<OPENCODE_PASSWORD>`).
pub fn basic_auth_header_v2(password: &str) -> String {
    encode_basic_auth(OPENCODE_USERNAME, password)
}

/// Configuration for a per-instance shared OpenCode 2.x server connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCode2ServerConfig {
    pub base_url: String,
    pub password: String,
    pub external: bool,
    pub info_timeout: Duration,
    pub silent_stream_timeout: Duration,
}

impl OpenCode2ServerConfig {
    pub fn new(base_url: impl Into<String>, password: impl Into<String>, external: bool) -> Self {
        Self {
            base_url: base_url.into(),
            password: password.into(),
            external,
            info_timeout: OPENCODE_V2_INFO_TIMEOUT,
            silent_stream_timeout: OPENCODE_V2_SILENT_STREAM_TIMEOUT,
        }
    }
}

/// Typed description of an OpenCode 2.x HTTP route relative to the server origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCode2Route {
    pub method: Method,
    pub path: String,
    pub query: Vec<(String, String)>,
}

impl OpenCode2Route {
    pub fn new(method: Method, path: String) -> Self {
        Self {
            method,
            path,
            query: Vec::new(),
        }
    }

    pub fn with_query(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.push((key.into(), value.into()));
        self
    }

    /// Joins this route onto a server `base_url`, trimming any trailing slash and preserving query params.
    pub fn url_for(&self, base_url: &str) -> String {
        let base = base_url.trim_end_matches('/');
        let mut out = format!("{base}{}", self.path);
        append_query_string(&mut out, &self.query);
        out
    }
}

/// Full OpenCode 2.x REST route builder matching `OpenCode2AdapterV2.testkit.ts`.
pub mod routes {
    use reqwest::Method;

    use super::OpenCode2Route;
    use crate::sse::percent_encode_segment;

    fn session_base(session_id: &str) -> String {
        format!("/api/session/{}", percent_encode_segment(session_id))
    }

    pub fn events() -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/event".to_owned())
    }
    pub fn server_info() -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/info".to_owned())
    }
    pub fn models() -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/model".to_owned())
    }
    pub fn agents() -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/agent".to_owned())
    }
    pub fn commands() -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/command".to_owned())
    }
    pub fn skills() -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/skill".to_owned())
    }
    pub fn session_active() -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/session/active".to_owned())
    }
    pub fn session_create() -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, "/api/session".to_owned())
    }
    pub fn session_get(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, session_base(session_id))
    }
    pub fn session_update(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::PATCH, session_base(session_id))
    }
    pub fn session_remove(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::DELETE, session_base(session_id))
    }
    pub fn session_prompt(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/prompt", session_base(session_id)))
    }
    pub fn session_command(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/command", session_base(session_id)))
    }
    pub fn session_compact(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/compact", session_base(session_id)))
    }
    pub fn session_interrupt(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/interrupt", session_base(session_id)))
    }
    pub fn session_switch_model(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/model", session_base(session_id)))
    }
    pub fn session_switch_agent(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/agent", session_base(session_id)))
    }
    pub fn session_move(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/move", session_base(session_id)))
    }
    pub fn session_synthetic(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/synthetic", session_base(session_id)))
    }
    pub fn session_fork(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/fork", session_base(session_id)))
    }
    pub fn session_revert_stage(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/revert/stage", session_base(session_id)))
    }
    pub fn session_revert_commit(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::POST, format!("{}/revert/commit", session_base(session_id)))
    }
    pub fn session_revert_clear(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::DELETE, format!("{}/revert", session_base(session_id)))
    }
}

/// Extended OpenCode 2.x REST routes (forms, permissions, inbox, RPC, MCP, shell, jobs).
pub mod extra_routes {
    use reqwest::Method;

    use super::OpenCode2Route;
    use crate::sse::percent_encode_segment;

    fn session_base(session_id: &str) -> String {
        format!("/api/session/{}", percent_encode_segment(session_id))
    }

    pub fn session_messages(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, format!("{}/message", session_base(session_id)))
    }
    pub fn session_permissions(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::GET,
            format!("{}/permission", session_base(session_id)),
        )
    }
    pub fn permission_reply(session_id: &str, request_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::POST,
            format!(
                "{}/permission/{}/reply",
                session_base(session_id),
                percent_encode_segment(request_id)
            ),
        )
    }
    pub fn session_forms(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, format!("{}/form", session_base(session_id)))
    }
    pub fn form_reply(session_id: &str, form_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::POST,
            format!(
                "{}/form/{}/reply",
                session_base(session_id),
                percent_encode_segment(form_id)
            ),
        )
    }
    pub fn form_cancel(session_id: &str, form_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::DELETE,
            format!(
                "{}/form/{}",
                session_base(session_id),
                percent_encode_segment(form_id)
            ),
        )
    }
    pub fn inbox_cancel(session_id: &str, inbox_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::DELETE,
            format!(
                "{}/inbox/{}",
                session_base(session_id),
                percent_encode_segment(inbox_id)
            ),
        )
    }
    pub fn rpc_call(rpc_id: &str, method: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::POST,
            format!(
                "/api/rpc/{}/{}",
                percent_encode_segment(rpc_id),
                percent_encode_segment(method)
            ),
        )
    }
    pub fn goal_get() -> OpenCode2Route {
        rpc_call("opencode.goal", "get")
    }
    pub fn mcp_put(server: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::PUT,
            format!("/api/experimental/mcp/{}", percent_encode_segment(server)),
        )
    }
    pub fn mcp_put_for_directory(server: &str, directory: &str) -> OpenCode2Route {
        mcp_put(server).with_query("directory", directory)
    }
    pub fn mcp_remove(server: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::DELETE,
            format!("/api/experimental/mcp/{}", percent_encode_segment(server)),
        )
    }
    pub fn mcp_remove_for_directory(server: &str, directory: &str) -> OpenCode2Route {
        mcp_remove(server).with_query("directory", directory)
    }
    pub fn shell_jobs(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/experimental/job".to_owned())
            .with_query("sessionID", session_id)
            .with_query("kind", "shell")
            .with_query("descendants", "true")
    }
    pub fn image_jobs(session_id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/experimental/job".to_owned())
            .with_query("sessionID", session_id)
            .with_query("kind", "image")
    }
    pub fn shell_list() -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, "/api/shell".to_owned())
    }
    pub fn shell_get(id: &str) -> OpenCode2Route {
        OpenCode2Route::new(Method::GET, format!("/api/shell/{}", percent_encode_segment(id)))
    }
    pub fn shell_output(id: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::GET,
            format!("/api/shell/{}/output", percent_encode_segment(id)),
        )
    }
    pub fn shell_remove(id: &str) -> OpenCode2Route {
        OpenCode2Route::new(
            Method::DELETE,
            format!("/api/shell/{}", percent_encode_segment(id)),
        )
    }
}

/// Strictly decoded OpenCode 2.x SSE event envelope (`{ type, data }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenCode2Event {
    #[serde(rename = "type")]
    pub event_type: String,
    pub data: Map<String, Value>,
}

impl OpenCode2Event {
    /// Use the same ownership checks while consuming and draining the raw stream.
    pub fn session_id(raw: &Value) -> Option<&str> {
        crate::opencode_interaction::session_owner(&raw["data"], Some(raw))
    }
}

/// Decoded SSE stream item including graceful fallback for unreadable execution events.
#[derive(Debug, Clone, PartialEq)]
pub enum OpenCode2StreamEvent {
    Event(OpenCode2Event),
    UnreadableExecutionStarted {
        session_id: String,
    },
    UnreadableExecutionEnded {
        execution_type: String,
        session_id: String,
    },
    Skipped {
        event_type: String,
    },
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn is_execution_end(event_type: &str) -> bool {
    OPENCODE_V2_EXECUTION_ENDS.contains(&event_type)
}

/// Decodes a raw OpenCode 2.x SSE `data` string with unreadable execution fallback.
pub fn decode_v2_sse_event(data: &str) -> OpenCode2StreamEvent {
    let mut raw = serde_json::from_str::<Value>(data).unwrap_or_default();
    let Some(kind) = json_str(&raw, "type") else {
        return OpenCode2StreamEvent::Skipped { event_type: "<unreadable>".into() };
    };
    let session_id = OpenCode2Event::session_id(&raw);
    let interaction = matches!(
        kind,
        "permission.asked" | "question.asked" | "form.asked" | "form.created"
    );
    if session_id.is_none()
        && (interaction || raw.get("sessionID").is_some() || raw["data"].get("sessionID").is_some())
    {
        return OpenCode2StreamEvent::Skipped { event_type: truncate_chars(kind, 80) };
    }
    if kind == "session.execution.started" || is_execution_end(kind) {
        let Some(owner) = session_id else {
            return OpenCode2StreamEvent::Skipped { event_type: kind.into() };
        };
        if json_non_empty_str(&raw["data"], "executionID").is_none() {
            return if is_execution_end(kind) {
                OpenCode2StreamEvent::UnreadableExecutionEnded {
                    execution_type: kind.into(),
                    session_id: owner.into(),
                }
            } else {
                OpenCode2StreamEvent::UnreadableExecutionStarted { session_id: owner.into() }
            };
        }
    }
    if kind.trim().is_empty() || !raw["data"].is_object() {
        return OpenCode2StreamEvent::Skipped { event_type: truncate_chars(kind, 80) };
    }
    let event_type = kind.to_owned();
    let inferred = session_id.filter(|_| raw["data"].get("sessionID").is_none()).map(str::to_owned);
    let Value::Object(mut data) = raw["data"].take() else {
        return OpenCode2StreamEvent::Skipped { event_type };
    };
    if let Some(owner) = inferred {
        data.insert("sessionID".into(), Value::String(owner));
    }
    OpenCode2StreamEvent::Event(OpenCode2Event { event_type, data })
}

/// Applies the configured silent-stream timeout to an SSE read future.
pub async fn await_sse_with_liveness<F, T>(
    endpoint: &str,
    timeout: Duration,
    fut: F,
) -> Result<T, RpcHttpProviderError>
where
    F: std::future::Future<Output = Result<T, RpcHttpProviderError>>,
{
    match tokio::time::timeout(timeout, fut).await {
        Ok(res) => res,
        Err(_) => Err(RpcHttpProviderError::Transport {
            endpoint: endpoint.to_owned(),
            reason: OPENCODE_V2_SILENT_STREAM_MESSAGE.to_owned(),
        }),
    }
}

/// Shared HTTP client for OpenCode 2.x with UTF-8 Basic auth preconfigured.
#[derive(Debug, Clone)]
pub struct OpenCode2Client {
    config: OpenCode2ServerConfig,
    http: Client,
}

impl OpenCode2Client {
    pub fn new(config: OpenCode2ServerConfig) -> Result<Self, RpcHttpProviderError> {
        let mut headers = HeaderMap::new();
        let auth_val = HeaderValue::from_str(&basic_auth_header_v2(&config.password)).map_err(
            |err| RpcHttpProviderError::MalformedFrame {
                endpoint: config.base_url.clone(),
                reason: format!("invalid Authorization header: {err}"),
            },
        )?;
        headers.insert(AUTHORIZATION, auth_val);
        let http = Client::builder()
            .default_headers(headers)
            .build()
            .map_err(|err| RpcHttpProviderError::Transport {
                endpoint: config.base_url.clone(),
                reason: format!("failed building reqwest client: {err}"),
            })?;
        Ok(Self { config, http })
    }

    pub fn config(&self) -> &OpenCode2ServerConfig {
        &self.config
    }

    /// Builds an authenticated `reqwest::RequestBuilder` for any v2 REST route.
    pub fn request(&self, route: &OpenCode2Route) -> reqwest::RequestBuilder {
        self.http
            .request(route.method.clone(), route.url_for(&self.config.base_url))
    }

    /// Opens the `GET /api/event` SSE stream (`Accept: text/event-stream`).
    pub async fn subscribe_events(&self) -> Result<reqwest::Response, RpcHttpProviderError> {
        let route = routes::events();
        let response = tokio::time::timeout(
            OPENCODE_V2_SUBSCRIPTION_TIMEOUT,
            self.request(&route)
                .header(ACCEPT, "text/event-stream")
                .send(),
        )
        .await
        .map_err(|_| RpcHttpProviderError::Transport {
            endpoint: self.config.base_url.clone(),
            reason: "timed out subscribing to /api/event".to_owned(),
        })?
        .map_err(|err| RpcHttpProviderError::Transport {
            endpoint: self.config.base_url.clone(),
            reason: err.to_string(),
        })?;
        self.check_status(response)
    }

    /// Verifies server readiness via `GET /api/info` within the 5-second probe budget.
    pub async fn verify_server_info(&self) -> Result<String, RpcHttpProviderError> {
        let route = routes::server_info();
        let response = tokio::time::timeout(self.config.info_timeout, self.request(&route).send())
            .await
            .map_err(|_| RpcHttpProviderError::Transport {
                endpoint: self.config.base_url.clone(),
                reason: "Timed out waiting for the OpenCode server.".to_owned(),
            })?
            .map_err(|err| RpcHttpProviderError::Transport {
                endpoint: self.config.base_url.clone(),
                reason: format!("Could not reach the OpenCode server: {err}"),
            })?;
        let response = self.check_status(response)?;
        let body: Value = response
            .json()
            .await
            .map_err(|err| RpcHttpProviderError::MalformedFrame {
                endpoint: self.config.base_url.clone(),
                reason: format!("The server is not an OpenCode 2 server: {err}"),
            })?;
        json_non_empty_str(&body, "version")
            .map(str::to_owned)
            .ok_or_else(|| RpcHttpProviderError::MalformedFrame {
                endpoint: self.config.base_url.clone(),
                reason: "OpenCode 2 server info response missing `version`".to_owned(),
            })
    }

    fn check_status(
        &self,
        response: reqwest::Response,
    ) -> Result<reqwest::Response, RpcHttpProviderError> {
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(RpcHttpProviderError::Unauthorized {
                endpoint: self.config.base_url.clone(),
            });
        }
        if !status.is_success() {
            return Err(RpcHttpProviderError::Transport {
                endpoint: self.config.base_url.clone(),
                reason: format!("The OpenCode server returned HTTP {}.", status.as_u16()),
            });
        }
        Ok(response)
    }
}

#[test]
fn silent_stream_allows_the_default_turn_idle_window() {
    let config = OpenCode2ServerConfig::new("http://127.0.0.1", "", true);
    assert!(config.silent_stream_timeout > Duration::from_secs(30 * 60));
    assert!(config.info_timeout < config.silent_stream_timeout);
}
