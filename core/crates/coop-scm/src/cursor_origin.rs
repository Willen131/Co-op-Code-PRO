use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::core::{
    ForgeDriver, PullRequestCreateRequest, PullRequestMergeRequest, PullRequestState,
    PullRequestSummary, RemoteRepositoryRef, ScmCredential, ScmError, SourceControlRateLimit,
    now_epoch_ms, parse_remote_host_and_path, retry_at_from_header,
    transport_safe_scm_error_value,
};

pub const CURSOR_ORIGIN_GIT_HOST: &str = "origin.cursor.com";
pub const CURSOR_ORIGIN_WEB_BASE_URL: &str = "https://cursor.com/codebase";
pub const CURSOR_ORIGIN_API_BASE_URL: &str = "https://api.cursor.com";
pub const ORIGIN_TIMEOUT_MS: u64 = 30_000;
pub const ORIGIN_SESSION_TTL_MS: u64 = 5 * 60_000;
pub const ORIGIN_MISSING_TOKEN_TTL_MS: u64 = 10_000;
pub const ORIGIN_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

pub struct CursorOriginForgeDriver;

impl ForgeDriver for CursorOriginForgeDriver {
    fn kind(&self) -> &'static str {
        "cursor-origin"
    }

    fn display_name(&self) -> &'static str {
        "Cursor Origin"
    }

    fn supports_issues(&self) -> bool {
        false
    }

    fn recognize_remote(&self, remote_url: &str) -> Option<RemoteRepositoryRef> {
        let (host, path) = parse_remote_host_and_path(remote_url)?;
        if host != CURSOR_ORIGIN_GIT_HOST {
            return None;
        }
        let mut parts = path.split('/');
        let owner = parts.next()?;
        let repo = parts.next()?;
        if parts.next().is_some() || owner.is_empty() || repo.is_empty() {
            return None;
        }
        Some(RemoteRepositoryRef {
            forge_kind: "cursor-origin".to_string(),
            host,
            owner: owner.to_string(),
            repo: repo.to_string(),
            project: None,
            web_url: format!("{CURSOR_ORIGIN_WEB_BASE_URL}/{owner}/{repo}"),
        })
    }

    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> {
        let trimmed = url.trim();
        let after_scheme = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))?;
        let clean = after_scheme.split(['?', '#']).next()?;
        let (host_port, rest) = clean.split_once('/')?;
        let host = host_port.split(':').next()?.to_ascii_lowercase();
        if host != "cursor.com" && host != "www.cursor.com" {
            return None;
        }
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() < 5 || parts[0] != "codebase" || parts[3] != "pull" {
            return None;
        }
        let (owner, repo) = (parts[1], parts[2]);
        let number = parts[4].parse::<u64>().ok().filter(|n| *n > 0)?;
        if owner.is_empty() || repo.is_empty() {
            return None;
        }
        Some((
            RemoteRepositoryRef {
                forge_kind: "cursor-origin".to_string(),
                host: CURSOR_ORIGIN_GIT_HOST.to_string(),
                owner: owner.to_ascii_lowercase(),
                repo: repo.to_ascii_lowercase(),
                project: None,
                web_url: format!("{CURSOR_ORIGIN_WEB_BASE_URL}/{owner}/{repo}"),
            },
            number,
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginAuthAccount {
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginAuthStatus {
    pub authenticated: bool,
    #[serde(rename = "tokenValid")]
    pub token_valid: Option<bool>,
    pub account: Option<OriginAuthAccount>,
    pub token: Option<String>,
}

pub fn parse_origin_auth_status(raw: &str) -> Option<OriginAuthStatus> {
    serde_json::from_str(raw).ok()
}

pub fn origin_account(status: &OriginAuthStatus) -> Option<String> {
    if !status.authenticated || status.token_valid == Some(false) {
        return None;
    }
    status.account.as_ref()?.email.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string)
}

pub fn origin_repository_path(owner: &str, repo: &str) -> String {
    format!("/v1/origin/repos/{}/{}", encode_segment(owner), encode_segment(repo))
}

fn encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

pub fn classify_origin_http_error(
    status: u16,
    body: &str,
    retry_after: Option<&str>,
    rate_limit_reset_sec: Option<&str>,
    now_ms: u64,
) -> ScmError {
    match status {
        401 => ScmError::AuthRequired {
            forge: "cursor-origin".to_string(),
            reason: "Cursor Origin CLI is not signed in. Run `origin auth login` and retry.".to_string(),
        },
        404 => ScmError::NotFound {
            forge: "cursor-origin".to_string(),
            resource: transport_safe_scm_error_value(body),
        },
        429 => {
            let reset_ms = rate_limit_reset_sec
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(|s| s.saturating_mul(1_000))
                .filter(|t| *t > now_ms);
            let retry_at = retry_at_from_header(retry_after, now_ms).or(reset_ms);
            ScmError::RateLimited {
                forge: "cursor-origin".to_string(),
                retry_after_ms: retry_at.map(|t| t.saturating_sub(now_ms)),
            }
        }
        _ => ScmError::Transport {
            forge: "cursor-origin".to_string(),
            detail: format!("HTTP {status}: {}", transport_safe_scm_error_value(body)),
        },
    }
}

#[derive(Debug, Clone)]
struct CachedOriginToken {
    credential: Option<ScmCredential>,
    expires_at_ms: u64,
}

#[derive(Debug, Default)]
pub struct OriginTokenCache {
    entry: Mutex<Option<CachedOriginToken>>,
}

impl OriginTokenCache {
    pub fn new() -> Self { Self::default() }

    pub fn get(&self, now_ms: u64) -> Option<Result<ScmCredential, ScmError>> {
        let guard = self.entry.lock();
        let cached = guard.as_ref()?;
        if cached.expires_at_ms <= now_ms {
            return None;
        }
        Some(cached.credential.clone().ok_or_else(|| ScmError::AuthRequired {
            forge: "cursor-origin".to_string(),
            reason: "Cursor Origin CLI token missing".to_string(),
        }))
    }

    pub fn put(&self, cred: Option<ScmCredential>, now_ms: u64) {
        let ttl = if cred.is_some() { ORIGIN_SESSION_TTL_MS } else { ORIGIN_MISSING_TOKEN_TTL_MS };
        *self.entry.lock() = Some(CachedOriginToken {
            credential: cred,
            expires_at_ms: now_ms.saturating_add(ttl),
        });
    }

    pub fn invalidate(&self) {
        *self.entry.lock() = None;
    }
}

async fn borrow_origin_token_from_cli() -> Option<ScmCredential> {
    let mut cmd = coop_process_guard::silent_tokio_command("origin");
    cmd.args(["auth", "status", "--json"]).env("NO_COLOR", "1").kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_millis(ORIGIN_TIMEOUT_MS), cmd.output()).await.ok()?.ok()?;
    if !output.status.success() || output.stdout.len() > ORIGIN_MAX_OUTPUT_BYTES {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let status = parse_origin_auth_status(&text)?;
    if !status.authenticated || status.token_valid == Some(false) {
        return None;
    }
    let token = status.token.as_deref().map(str::trim).filter(|s| !s.is_empty())?.to_string();
    let username = origin_account(&status);
    Some(ScmCredential {
        host: CURSOR_ORIGIN_GIT_HOST.to_string(),
        token,
        username,
        source: "origin-cli".to_string(),
    })
}

pub struct CursorOriginClient {
    http: crate::http::ForgeHttp,
    pub tokens: Arc<OriginTokenCache>,
    pub rate_limit: Arc<SourceControlRateLimit>,
}

impl CursorOriginClient {
    pub fn new(tokens: Arc<OriginTokenCache>, rate_limit: Arc<SourceControlRateLimit>) -> Result<Self, ScmError> {
        let http = crate::http::ForgeHttp::new("cursor-origin", Duration::from_millis(ORIGIN_TIMEOUT_MS))?;
        Ok(Self { http, tokens, rate_limit })
    }

    async fn get_credential(&self) -> Result<ScmCredential, ScmError> {
        let now_ms = now_epoch_ms();
        if let Some(cached) = self.tokens.get(now_ms) {
            return cached;
        }
        let fetched = borrow_origin_token_from_cli().await;
        self.tokens.put(fetched.clone(), now_ms);
        fetched.ok_or_else(|| ScmError::AuthRequired {
            forge: "cursor-origin".to_string(),
            reason: "Cursor Origin CLI is not signed in. Run `origin auth login` and retry.".to_string(),
        })
    }

    pub async fn api_json(&self, method: Method, path: &str, body: Option<&Value>, interactive: bool) -> Result<Value, ScmError> {
        if !path.starts_with('/') {
            return Err(ScmError::InvalidInput {
                forge: "cursor-origin".into(),
                reason: "expected a Cursor Origin API path".into(),
            });
        }
        let cred = self.get_credential().await?;
        let scope = cred.username.clone().unwrap_or_default();
        let now_ms = now_epoch_ms();
        let lease = self.rate_limit.check("cursor-origin", CURSOR_ORIGIN_GIT_HOST, &scope, interactive, now_ms)?;
        let url = format!("{CURSOR_ORIGIN_API_BASE_URL}{path}");
        let mut req = self.http.request(method, &url).header("user-agent", "coop").bearer_auth(&cred.token);
        if let Some(payload) = body { req = req.json(payload); }
        let mut resp = req.send().await.map_err(|e| ScmError::Transport {
            forge: "cursor-origin".to_string(),
            detail: transport_safe_scm_error_value(&e.to_string()),
        })?;
        let status = resp.status();
        let retry_after = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(ToString::to_string);
        let reset = resp.headers().get("x-ratelimit-reset").and_then(|v| v.to_str().ok()).map(ToString::to_string);
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| ScmError::Transport {
            forge: "cursor-origin".to_string(),
            detail: transport_safe_scm_error_value(&e.to_string()),
        })? {
            if buf.len().saturating_add(chunk.len()) > ORIGIN_MAX_OUTPUT_BYTES {
                return Err(ScmError::Transport { forge: "cursor-origin".to_string(), detail: "response exceeded 8 MiB cap".to_string() });
            }
            buf.extend_from_slice(&chunk);
        }
        let body_text = String::from_utf8_lossy(&buf);
        if status == StatusCode::UNAUTHORIZED {
            self.tokens.invalidate();
        }
        if !status.is_success() {
            let err = classify_origin_http_error(status.as_u16(), &body_text, retry_after.as_deref(), reset.as_deref(), now_epoch_ms());
            if let ScmError::RateLimited { retry_after_ms, .. } = &err {
                let retry_at = retry_after_ms.map(|d| now_epoch_ms().saturating_add(d));
                self.rate_limit.record_rate_limit("cursor-origin", CURSOR_ORIGIN_GIT_HOST, &scope, lease, retry_at, now_epoch_ms());
            }
            return Err(err);
        }
        self.rate_limit.record_success("cursor-origin", CURSOR_ORIGIN_GIT_HOST, &scope, lease, now_epoch_ms());
        if buf.is_empty() { return Ok(Value::Null); }
        serde_json::from_slice(&buf).map_err(|e| ScmError::Transport {
            forge: "cursor-origin".to_string(),
            detail: transport_safe_scm_error_value(&e.to_string()),
        })
    }

    pub async fn list_pull_requests(&self, repo: &RemoteRepositoryRef, interactive: bool) -> Result<Vec<PullRequestSummary>, ScmError> {
        let path = format!("{}/pulls", origin_repository_path(&repo.owner, &repo.repo));
        let val = self.api_json(Method::GET, &path, None, interactive).await?;
        let arr = val.get("pulls").and_then(Value::as_array).or_else(|| val.as_array());
        Ok(arr.map(|a| a.iter().filter_map(|v| parse_origin_pr(v, repo)).collect()).unwrap_or_default())
    }

    pub async fn create_pull_request(&self, repo: &RemoteRepositoryRef, req: &PullRequestCreateRequest) -> Result<PullRequestSummary, ScmError> {
        let path = format!("{}/pulls", origin_repository_path(&repo.owner, &repo.repo));
        let body = json!({ "title": req.title, "body": req.body, "headBranch": req.head_branch, "baseBranch": req.base_branch, "draft": req.draft });
        let val = self.api_json(Method::POST, &path, Some(&body), true).await?;
        parse_origin_pr(&val, repo).ok_or_else(|| ScmError::Transport { forge: "cursor-origin".to_string(), detail: "invalid PR response".to_string() })
    }

    pub async fn merge_pull_request(&self, repo: &RemoteRepositoryRef, req: &PullRequestMergeRequest) -> Result<(), ScmError> {
        let path = format!("{}/pulls/{}/merge", origin_repository_path(&repo.owner, &repo.repo), req.number);
        let mut body = json!({ "method": req.method });
        if let Some(sha) = &req.expected_head_sha { body["expectedHeadSha"] = json!(sha); }
        self.api_json(Method::POST, &path, Some(&body), true).await?;
        Ok(())
    }
}

pub fn parse_origin_pr(v: &Value, repo: &RemoteRepositoryRef) -> Option<PullRequestSummary> {
    let number = v.get("number")?.as_u64()?;
    let state_str = v.get("state").and_then(Value::as_str).unwrap_or("open").to_ascii_lowercase();
    let state = match state_str.as_str() {
        "merged" => PullRequestState::Merged,
        "closed" => PullRequestState::Closed,
        _ if v.get("draft").and_then(Value::as_bool) == Some(true) => PullRequestState::Draft,
        _ => PullRequestState::Open,
    };
    Some(PullRequestSummary {
        forge_kind: "cursor-origin".to_string(),
        number,
        title: v.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
        body: v.get("body").and_then(Value::as_str).unwrap_or_default().to_string(),
        state,
        head_branch: v.get("headBranch").or_else(|| v.get("head")).and_then(Value::as_str).unwrap_or_default().to_string(),
        base_branch: v.get("baseBranch").or_else(|| v.get("base")).and_then(Value::as_str).unwrap_or_default().to_string(),
        head_sha: v.get("headSha").and_then(Value::as_str).unwrap_or_default().to_string(),
        web_url: format!("{CURSOR_ORIGIN_WEB_BASE_URL}/{}/{}/pull/{number}", repo.owner, repo.repo),
        author: v.get("author").and_then(Value::as_str).map(ToString::to_string),
        checks: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_origin_remotes_and_pr_urls() {
        let drv = CursorOriginForgeDriver;
        assert!(!drv.supports_issues());
        let r = drv.recognize_remote("https://origin.cursor.com/acme/repo.git");
        assert_eq!(r.as_ref().map(|x| x.web_url.as_str()), Some("https://cursor.com/codebase/acme/repo"));
        assert!(drv.recognize_remote("https://github.com/acme/repo.git").is_none());
        let parsed = drv.parse_change_request_url("https://www.cursor.com/codebase/Acme/Repo/pull/19?tab=diff");
        assert_eq!(parsed.map(|(x, n)| (x.host, x.owner, x.repo, n)), Some(("origin.cursor.com".into(), "acme".into(), "repo".into(), 19)));
        assert_eq!(origin_repository_path("acme", "my repo"), "/v1/origin/repos/acme/my%20repo");
    }

    #[test]
    fn parses_auth_status_and_caches_with_ttls() {
        let raw = r#"{"authenticated":true,"tokenValid":true,"account":{"email":"a@b.com"},"token":"tok"}"#;
        let st = parse_origin_auth_status(raw);
        assert_eq!(st.as_ref().and_then(origin_account), Some("a@b.com".into()));
        let invalid = parse_origin_auth_status(r#"{"authenticated":true,"tokenValid":false,"account":{"email":"a@b.com"}}"#);
        assert_eq!(invalid.as_ref().and_then(origin_account), None);

        let cache = OriginTokenCache::new();
        let cred = ScmCredential { host: CURSOR_ORIGIN_GIT_HOST.into(), token: "t".into(), username: Some("a@b.com".into()), source: "origin-cli".into() };
        cache.put(Some(cred), 1_000);
        assert!(cache.get(ORIGIN_SESSION_TTL_MS).is_some());
        assert!(cache.get(1_000 + ORIGIN_SESSION_TTL_MS).is_none());
        cache.put(None, 2_000);
        assert!(matches!(cache.get(5_000), Some(Err(ScmError::AuthRequired { .. }))));
        assert!(cache.get(12_000).is_none());
    }

    #[test]
    fn classifies_origin_http_errors() {
        assert!(matches!(classify_origin_http_error(401, "", None, None, 1_000), ScmError::AuthRequired { .. }));
        assert!(matches!(classify_origin_http_error(404, "missing", None, None, 1_000), ScmError::NotFound { .. }));
        assert!(matches!(
            classify_origin_http_error(429, "", Some("30"), None, 1_000),
            ScmError::RateLimited { retry_after_ms: Some(30_000), .. }
        ));
    }
}
