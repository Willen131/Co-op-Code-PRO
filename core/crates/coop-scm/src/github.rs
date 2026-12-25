use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use reqwest::{Client, Method, StatusCode, header::HeaderMap};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::core::{
    CiCheckRun, ForgeDriver, IssueCreateRequest, IssueState, IssueSummary,
    PullRequestCreateRequest, PullRequestMergeRequest, PullRequestState, PullRequestSummary,
    RemoteRepositoryRef, ScmCredential, ScmError, SourceControlRateLimit, normalize_host,
    now_epoch_ms, parse_remote_host_and_path, retry_at_from_header,
    transport_safe_scm_error_value,
};

pub const GITHUB_API_TIMEOUT_MS: u64 = 30_000;
pub const GITHUB_MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub const GITHUB_TOKEN_TTL_MS: u64 = 5 * 60_000;
pub const GITHUB_MISSING_TOKEN_TTL_MS: u64 = 10_000;
pub const GITHUB_API_VERSION: &str = "2022-11-28";
pub const RESERVE_RATIO: f64 = 0.10;

pub struct GitHubForgeDriver;

impl ForgeDriver for GitHubForgeDriver {
    fn kind(&self) -> &'static str { "github" }
    fn display_name(&self) -> &'static str { "GitHub" }
    fn recognize_remote(&self, remote_url: &str) -> Option<RemoteRepositoryRef> {
        let (host, path) = parse_remote_host_and_path(remote_url)?;
        if !is_github_host(&host) { return None; }
        let (owner, repo) = split_owner_repo(&path)?;
        Some(RemoteRepositoryRef {
            forge_kind: "github".into(), host: host.clone(), owner: owner.into(),
            repo: repo.into(), project: None, web_url: format!("https://{host}/{owner}/{repo}"),
        })
    }
    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> {
        let t = url.trim();
        let after = t.strip_prefix("https://").or_else(|| t.strip_prefix("http://"))?;
        let (hp, rest) = after.split(['?', '#']).next()?.split_once('/')?;
        let host = hp.rsplit_once('@').map(|(_, h)| h).unwrap_or(hp).split(':').next()?.to_ascii_lowercase();
        let parts: Vec<&str> = rest.split('/').collect();
        if host.is_empty() || parts.len() < 4 || parts[2] != "pull" { return None; }
        let (owner, repo) = (parts[0], parts[1]);
        if !is_valid_repo_segment(owner) || !is_valid_repo_segment(repo) { return None; }
        let number = parts[3].parse::<u64>().ok().filter(|n| *n > 0)?;
        Some((RemoteRepositoryRef {
            forge_kind: "github".into(), host: host.clone(), owner: owner.into(),
            repo: repo.into(), project: None, web_url: format!("https://{host}/{owner}/{repo}"),
        }, number))
    }
}

pub fn is_github_host(hostname: &str) -> bool {
    let host = normalize_host(hostname);
    host == "github.com" || host.ends_with(".ghe.com") || host.split('.').any(|l| l == "github")
}

pub fn is_valid_github_hostname(host: &str) -> bool {
    let (name, port) = host.split_once(':').map(|(n, p)| (n, Some(p))).unwrap_or((host, None));
    if name.is_empty() || name.starts_with('.') || name.ends_with('.') { return false; }
    let labels_ok = name.split('.').all(|l| {
        !l.is_empty() && !l.starts_with('-') && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    labels_ok && port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
}

fn is_valid_repo_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn split_owner_repo(path: &str) -> Option<(&str, &str)> {
    let mut parts = path.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if parts.next().is_some() || !is_valid_repo_segment(owner) || !is_valid_repo_segment(repo) {
        return None;
    }
    Some((owner, repo))
}

pub fn github_api_base_url(host: &str) -> String {
    let normalized = normalize_host(host);
    if normalized == "github.com" {
        "https://api.github.com".to_string()
    } else if normalized.ends_with(".ghe.com") {
        format!("https://api.{normalized}")
    } else {
        format!("https://{normalized}/api/v3")
    }
}

pub fn credential_fingerprint(host: &str, token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    format!("{}:{hex}", normalize_host(host))
}

#[derive(Debug, Clone, Copy)]
struct QuotaSnapshot {
    limit: u64,
    remaining: u64,
    reset_at_ms: u64,
}

#[derive(Debug, Default)]
pub struct GitHubQuota {
    snapshots: Mutex<HashMap<(String, String, String), QuotaSnapshot>>,
}

impl GitHubQuota {
    pub fn new() -> Self { Self::default() }

    pub fn admit(&self, host: &str, resource: &str, credential_scope: &str, allow_reserve: bool, now_ms: u64) -> Result<(), ScmError> {
        let key = (normalize_host(host), resource.to_string(), credential_scope.to_string());
        let guard = self.snapshots.lock();
        let Some(snap) = guard.get(&key) else { return Ok(()); };
        if snap.reset_at_ms <= now_ms { return Ok(()); }
        let floor = if allow_reserve { 1.0 } else { (snap.limit as f64) * RESERVE_RATIO };
        if (snap.remaining as f64) >= floor { return Ok(()); }
        Err(ScmError::RateLimited { forge: "github".to_string(), retry_after_ms: Some(snap.reset_at_ms.saturating_sub(now_ms)) })
    }

    pub fn observe(&self, host: &str, credential_scope: &str, headers: &[(&str, &str)]) {
        let (mut res, mut lim, mut rem, mut rst) = (None, None, None, None);
        for (k, v) in headers {
            match k.to_ascii_lowercase().as_str() {
                "x-ratelimit-resource" => res = Some(v.trim()),
                "x-ratelimit-limit" => lim = v.trim().parse::<u64>().ok(),
                "x-ratelimit-remaining" => rem = v.trim().parse::<u64>().ok(),
                "x-ratelimit-reset" => rst = v.trim().parse::<u64>().ok(),
                _ => {}
            }
        }
        let (Some(res), Some(lim), Some(rem), Some(rst)) = (res, lim, rem, rst) else { return };
        if res.is_empty() || lim == 0 { return; }
        let reset_at_ms = rst.saturating_mul(1_000);
        let key = (normalize_host(host), res.to_string(), credential_scope.to_string());
        let mut guard = self.snapshots.lock();
        if let Some(prev) = guard.get(&key) && reset_at_ms < prev.reset_at_ms { return; }
        guard.insert(key, QuotaSnapshot { limit: lim, remaining: rem, reset_at_ms });
    }
}

#[derive(Debug, Clone)]
struct CachedCliToken {
    credential: Option<ScmCredential>,
    expires_at_ms: u64,
}

#[derive(Debug, Default)]
pub struct GitHubCredentialResolver {
    cli_cache: Mutex<HashMap<String, CachedCliToken>>,
}

impl GitHubCredentialResolver {
    pub fn new() -> Self { Self::default() }

    pub fn resolve_env_token(host: &str, env_map: &HashMap<String, String>) -> Option<String> {
        let host = normalize_host(host);
        if !is_valid_github_hostname(&host) { return None; }
        let is_dotcom = host == "github.com" || host.ends_with(".ghe.com");
        let names: &[&str] = if is_dotcom {
            &["GH_TOKEN", "GITHUB_TOKEN"]
        } else if env_map.get("GH_HOST").is_some_and(|h| normalize_host(h) == host) {
            &["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
        } else { &[] };
        names.iter().find_map(|n| env_map.get(*n).map(|v| v.trim().to_string()).filter(|s| !s.is_empty()))
    }

    pub fn resolve_with_priority(
        host: &str, settings_token: Option<&str>, app_token: Option<&str>,
        env_map: &HashMap<String, String>, cli_fallback: impl FnOnce() -> Option<String>,
    ) -> Result<ScmCredential, ScmError> {
        let normalized = normalize_host(host);
        if !is_valid_github_hostname(&normalized) {
            return Err(ScmError::InvalidInput { forge: "github".into(), reason: "invalid GitHub hostname".into() });
        }
        let mk = |t: String, source: &str| ScmCredential { host: normalized.clone(), token: t, username: None, source: source.into() };
        if let Some(t) = settings_token.map(str::trim).filter(|s| !s.is_empty()) { return Ok(mk(t.into(), "settings")); }
        if let Some(t) = app_token.map(str::trim).filter(|s| !s.is_empty()) { return Ok(mk(t.into(), "app")); }
        if let Some(t) = Self::resolve_env_token(&normalized, env_map) { return Ok(mk(t, "env")); }
        if let Some(t) = cli_fallback().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) { return Ok(mk(t, "gh")); }
        Err(ScmError::AuthRequired {
            forge: "github".into(),
            reason: format!("no GitHub credential for {normalized}; run `gh auth login --hostname {normalized}`"),
        })
    }

    pub async fn resolve(&self, host: &str, settings_token: Option<&str>, app_token: Option<&str>) -> Result<ScmCredential, ScmError> {
        let normalized = normalize_host(host);
        if !is_valid_github_hostname(&normalized) {
            return Err(ScmError::InvalidInput { forge: "github".into(), reason: "invalid GitHub hostname".into() });
        }
        let env_map: HashMap<String, String> = std::env::vars().collect();
        if let Ok(cred) = Self::resolve_with_priority(&normalized, settings_token, app_token, &env_map, || None) { return Ok(cred); }
        let now_ms = now_epoch_ms();
        if let Some(cached) = self.cli_cache.lock().get(&normalized).cloned() && cached.expires_at_ms > now_ms {
            return cached.credential.ok_or_else(|| ScmError::AuthRequired { forge: "github".into(), reason: format!("no GitHub CLI token for {normalized}") });
        }
        let fetched = fetch_gh_cli_token(&normalized).await;
        let ttl = if fetched.is_some() { GITHUB_TOKEN_TTL_MS } else { GITHUB_MISSING_TOKEN_TTL_MS };
        let cred = fetched.map(|token| ScmCredential { host: normalized.clone(), token, username: None, source: "gh".into() });
        self.cli_cache.lock().insert(normalized.clone(), CachedCliToken { credential: cred.clone(), expires_at_ms: now_ms.saturating_add(ttl) });
        cred.ok_or_else(|| ScmError::AuthRequired { forge: "github".into(), reason: format!("no GitHub CLI token for {normalized}") })
    }

    pub fn invalidate(&self, host: &str) { self.cli_cache.lock().remove(&normalize_host(host)); }
}

async fn fetch_gh_cli_token(host: &str) -> Option<String> {
    let mut cmd = coop_process_guard::silent_tokio_command("gh");
    cmd.args(["auth", "token", "--hostname", host])
        .env("GH_DEBUG", "")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_ENTERPRISE_TOKEN", "")
        .env("GITHUB_ENTERPRISE_TOKEN", "")
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(10), cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!token.is_empty()).then_some(token)
}

pub struct GitHubClient {
    http: Client,
    pub quota: Arc<GitHubQuota>,
    pub rate_limit: Arc<SourceControlRateLimit>,
    pub credentials: Arc<GitHubCredentialResolver>,
    settings_token: Option<String>,
    app_token: Option<String>,
}

impl GitHubClient {
    pub fn new(
        quota: Arc<GitHubQuota>,
        rate_limit: Arc<SourceControlRateLimit>,
        credentials: Arc<GitHubCredentialResolver>,
    ) -> Result<Self, ScmError> {
        let http = Client::builder()
            .timeout(Duration::from_millis(GITHUB_API_TIMEOUT_MS))
            .user_agent("coop")
            .build()
            .map_err(|e| ScmError::Transport {
                forge: "github".to_string(),
                detail: transport_safe_scm_error_value(&e.to_string()),
            })?;
        Ok(Self { http, quota, rate_limit, credentials, settings_token: None, app_token: None })
    }

    pub fn with_tokens(mut self, settings_token: Option<String>, app_token: Option<String>) -> Self {
        self.settings_token = settings_token;
        self.app_token = app_token;
        self
    }

    async fn request_bytes(
        &self,
        host: &str,
        method: Method,
        url: &str,
        accept: &str,
        body: Option<&Value>,
        interactive: bool,
    ) -> Result<(StatusCode, Vec<u8>), ScmError> {
        let cred = self
            .credentials
            .resolve(host, self.settings_token.as_deref(), self.app_token.as_deref())
            .await?;
        let scope = credential_fingerprint(host, &cred.token);
        let now_ms = now_epoch_ms();
        let resource = if url.contains("/search/") { "search" } else { "core" };
        self.quota.admit(host, resource, &scope, interactive, now_ms)?;
        let lease = self.rate_limit.check("github", host, &scope, interactive, now_ms)?;

        let mut req = self
            .http
            .request(method, url)
            .bearer_auth(&cred.token)
            .header("accept", accept)
            .header("x-github-api-version", GITHUB_API_VERSION);
        if let Some(payload) = body {
            req = req.json(payload);
        }
        let mut resp = req.send().await.map_err(|e| ScmError::Transport {
            forge: "github".to_string(),
            detail: transport_safe_scm_error_value(&e.to_string()),
        })?;
        let status = resp.status();
        let pairs = header_pairs(resp.headers());
        let refs: Vec<(&str, &str)> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        self.quota.observe(host, &scope, &refs);
        if status == StatusCode::TOO_MANY_REQUESTS || is_secondary_rate_limited(status, &refs) {
            let retry_after = refs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
                .map(|(_, v)| *v);
            let retry_at = retry_at_from_header(retry_after, now_epoch_ms());
            self.rate_limit.record_rate_limit("github", host, &scope, lease, retry_at, now_epoch_ms());
            return Err(ScmError::RateLimited {
                forge: "github".to_string(),
                retry_after_ms: retry_at.map(|t| t.saturating_sub(now_epoch_ms())),
            });
        }
        let bytes = read_capped_bytes(&mut resp, GITHUB_MAX_RESPONSE_BYTES).await?;
        if status == StatusCode::UNAUTHORIZED {
            return Err(ScmError::AuthRequired {
                forge: "github".to_string(),
                reason: format!("GitHub refused credential for {host}"),
            });
        }
        if status == StatusCode::NOT_FOUND {
            return Err(ScmError::NotFound {
                forge: "github".to_string(),
                resource: transport_safe_scm_error_value(url),
            });
        }
        if status.is_success() {
            self.rate_limit.record_success("github", host, &scope, lease, now_epoch_ms());
        }
        Ok((status, bytes))
    }
}

impl GitHubClient {
    async fn api_json(&self, host: &str, method: Method, path: &str, body: Option<&Value>, interactive: bool) -> Result<Value, ScmError> {
        let url = format!("{}{path}", github_api_base_url(host));
        let (status, bytes) = self.request_bytes(host, method, &url, "application/vnd.github+json", body, interactive).await?;
        if !status.is_success() {
            return Err(ScmError::Transport { forge: "github".to_string(), detail: format!("HTTP {}", status.as_u16()) });
        }
        if bytes.is_empty() { return Ok(Value::Null); }
        serde_json::from_slice(&bytes).map_err(|e| ScmError::Transport { forge: "github".to_string(), detail: transport_safe_scm_error_value(&e.to_string()) })
    }

    pub async fn list_pull_requests(&self, repo: &RemoteRepositoryRef, state: &str, interactive: bool) -> Result<Vec<PullRequestSummary>, ScmError> {
        let path = format!("/repos/{}/{}/pulls?state={state}&per_page=99", repo.owner, repo.repo);
        let val = self.api_json(&repo.host, Method::GET, &path, None, interactive).await?;
        Ok(val.as_array().map(|a| a.iter().filter_map(parse_pr_json).collect()).unwrap_or_default())
    }

    pub async fn get_pull_request(&self, repo: &RemoteRepositoryRef, number: u64, interactive: bool) -> Result<PullRequestSummary, ScmError> {
        let val = self.api_json(&repo.host, Method::GET, &format!("/repos/{}/{}/pulls/{number}", repo.owner, repo.repo), None, interactive).await?;
        parse_pr_json(&val).ok_or_else(|| ScmError::Transport { forge: "github".to_string(), detail: "invalid PR response".to_string() })
    }

    pub async fn create_pull_request(&self, repo: &RemoteRepositoryRef, req: &PullRequestCreateRequest) -> Result<PullRequestSummary, ScmError> {
        let body = json!({ "title": req.title, "body": req.body, "head": req.head_branch, "base": req.base_branch, "draft": req.draft });
        let val = self.api_json(&repo.host, Method::POST, &format!("/repos/{}/{}/pulls", repo.owner, repo.repo), Some(&body), true).await?;
        parse_pr_json(&val).ok_or_else(|| ScmError::Transport { forge: "github".to_string(), detail: "invalid PR response".to_string() })
    }

    pub async fn update_pull_request(&self, repo: &RemoteRepositoryRef, number: u64, patch: &Value) -> Result<PullRequestSummary, ScmError> {
        let val = self.api_json(&repo.host, Method::PATCH, &format!("/repos/{}/{}/pulls/{number}", repo.owner, repo.repo), Some(patch), true).await?;
        parse_pr_json(&val).ok_or_else(|| ScmError::Transport { forge: "github".to_string(), detail: "invalid PR response".to_string() })
    }

    pub async fn merge_pull_request(&self, repo: &RemoteRepositoryRef, req: &PullRequestMergeRequest) -> Result<bool, ScmError> {
        let mut body = json!({ "merge_method": req.method });
        if let Some(sha) = &req.expected_head_sha { body["sha"] = json!(sha); }
        if let Some(title) = &req.commit_title { body["commit_title"] = json!(title); }
        let val = self.api_json(&repo.host, Method::PUT, &format!("/repos/{}/{}/pulls/{}/merge", repo.owner, repo.repo, req.number), Some(&body), true).await?;
        Ok(val.get("merged").and_then(Value::as_bool).unwrap_or(false))
    }

    pub async fn submit_review(&self, repo: &RemoteRepositoryRef, number: u64, event: &str, body: &str, commit_id: Option<&str>) -> Result<(), ScmError> {
        let mut payload = json!({ "event": event, "body": body });
        if let Some(sha) = commit_id { payload["commit_id"] = json!(sha); }
        self.api_json(&repo.host, Method::POST, &format!("/repos/{}/{}/pulls/{number}/reviews", repo.owner, repo.repo), Some(&payload), true).await?;
        Ok(())
    }

    pub async fn create_pr_comment(&self, repo: &RemoteRepositoryRef, number: u64, body: &str) -> Result<(), ScmError> {
        self.api_json(&repo.host, Method::POST, &format!("/repos/{}/{}/issues/{number}/comments", repo.owner, repo.repo), Some(&json!({ "body": body })), true).await?;
        Ok(())
    }

    pub async fn list_check_runs(&self, repo: &RemoteRepositoryRef, git_ref: &str, interactive: bool) -> Result<Vec<CiCheckRun>, ScmError> {
        let val = self.api_json(&repo.host, Method::GET, &format!("/repos/{}/{}/commits/{git_ref}/check-runs?per_page=99", repo.owner, repo.repo), None, interactive).await?;
        Ok(val.get("check_runs").and_then(Value::as_array).map(|a| a.iter().filter_map(parse_check_run_json).collect()).unwrap_or_default())
    }

    pub async fn rerun_workflow_run(&self, repo: &RemoteRepositoryRef, run_id: u64) -> Result<(), ScmError> {
        self.api_json(&repo.host, Method::POST, &format!("/repos/{}/{}/actions/runs/{run_id}/rerun", repo.owner, repo.repo), None, true).await?;
        Ok(())
    }

    pub async fn list_issues(&self, repo: &RemoteRepositoryRef, state: &str, interactive: bool) -> Result<Vec<IssueSummary>, ScmError> {
        let val = self.api_json(&repo.host, Method::GET, &format!("/repos/{}/{}/issues?state={state}&per_page=99", repo.owner, repo.repo), None, interactive).await?;
        Ok(val.as_array().map(|a| a.iter().filter(|v| v.get("pull_request").is_none()).filter_map(parse_issue_json).collect()).unwrap_or_default())
    }

    pub async fn get_issue(&self, repo: &RemoteRepositoryRef, number: u64, interactive: bool) -> Result<IssueSummary, ScmError> {
        let val = self.api_json(&repo.host, Method::GET, &format!("/repos/{}/{}/issues/{number}", repo.owner, repo.repo), None, interactive).await?;
        parse_issue_json(&val).ok_or_else(|| ScmError::Transport { forge: "github".to_string(), detail: "invalid issue response".to_string() })
    }

    pub async fn create_issue(&self, repo: &RemoteRepositoryRef, req: &IssueCreateRequest) -> Result<IssueSummary, ScmError> {
        let body = json!({ "title": req.title, "body": req.body, "labels": req.labels });
        let val = self.api_json(&repo.host, Method::POST, &format!("/repos/{}/{}/issues", repo.owner, repo.repo), Some(&body), true).await?;
        parse_issue_json(&val).ok_or_else(|| ScmError::Transport { forge: "github".to_string(), detail: "invalid issue response".to_string() })
    }

    pub async fn update_issue(&self, repo: &RemoteRepositoryRef, number: u64, patch: &Value) -> Result<IssueSummary, ScmError> {
        let val = self.api_json(&repo.host, Method::PATCH, &format!("/repos/{}/{}/issues/{number}", repo.owner, repo.repo), Some(patch), true).await?;
        parse_issue_json(&val).ok_or_else(|| ScmError::Transport { forge: "github".to_string(), detail: "invalid issue response".to_string() })
    }

    pub async fn is_repository_starred(&self, repo: &RemoteRepositoryRef, interactive: bool) -> Result<bool, ScmError> {
        let url = format!("{}/user/starred/{}/{}", github_api_base_url(&repo.host), repo.owner, repo.repo);
        match self.request_bytes(&repo.host, Method::GET, &url, "application/vnd.github+json", None, interactive).await {
            Ok((status, _)) => Ok(status == StatusCode::NO_CONTENT || status.is_success()),
            Err(ScmError::NotFound { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub async fn star_repository(&self, repo: &RemoteRepositoryRef) -> Result<(), ScmError> {
        let url = format!("{}/user/starred/{}/{}", github_api_base_url(&repo.host), repo.owner, repo.repo);
        let (status, _) = self.request_bytes(&repo.host, Method::PUT, &url, "application/vnd.github+json", None, true).await?;
        if status.is_success() { Ok(()) } else { Err(ScmError::Transport { forge: "github".to_string(), detail: format!("HTTP {}", status.as_u16()) }) }
    }

    pub async fn fetch_media(&self, host: &str, url: &str, interactive: bool) -> Result<Vec<u8>, ScmError> {
        let (status, bytes) = self.request_bytes(host, Method::GET, url, "*/*", None, interactive).await?;
        if status.is_success() { Ok(bytes) } else { Err(ScmError::Transport { forge: "github".to_string(), detail: format!("HTTP {}", status.as_u16()) }) }
    }
}

fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers.iter().filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string()))).collect()
}

fn is_secondary_rate_limited(status: StatusCode, headers: &[(&str, &str)]) -> bool {
    status == StatusCode::FORBIDDEN
        && headers.iter().any(|(k, v)| {
            (k.eq_ignore_ascii_case("x-ratelimit-remaining") && v.trim() == "0")
                || k.eq_ignore_ascii_case("retry-after")
        })
}

async fn read_capped_bytes(resp: &mut reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, ScmError> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| ScmError::Transport {
        forge: "github".to_string(), detail: transport_safe_scm_error_value(&e.to_string()),
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ScmError::Transport { forge: "github".to_string(), detail: "response exceeded 8 MiB cap".to_string() });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub fn parse_pr_json(v: &Value) -> Option<PullRequestSummary> {
    let state = if v.get("merged_at").is_some_and(|m| !m.is_null()) || v.get("merged").and_then(Value::as_bool) == Some(true) {
        PullRequestState::Merged
    } else if v.get("state").and_then(Value::as_str) == Some("closed") {
        PullRequestState::Closed
    } else if v.get("draft").and_then(Value::as_bool) == Some(true) {
        PullRequestState::Draft
    } else {
        PullRequestState::Open
    };
    Some(PullRequestSummary {
        forge_kind: "github".to_string(),
        number: v.get("number")?.as_u64()?,
        title: v.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
        body: v.get("body").and_then(Value::as_str).unwrap_or_default().to_string(),
        state,
        head_branch: v.pointer("/head/ref").and_then(Value::as_str).unwrap_or_default().to_string(),
        base_branch: v.pointer("/base/ref").and_then(Value::as_str).unwrap_or_default().to_string(),
        head_sha: v.pointer("/head/sha").and_then(Value::as_str).unwrap_or_default().to_string(),
        web_url: v.get("html_url").and_then(Value::as_str).unwrap_or_default().to_string(),
        author: v.pointer("/user/login").and_then(Value::as_str).map(ToString::to_string),
        checks: Vec::new(),
    })
}

pub fn parse_issue_json(v: &Value) -> Option<IssueSummary> {
    let number = v.get("number")?.as_u64()?;
    let state = if v.get("state").and_then(Value::as_str) == Some("closed") { IssueState::Closed } else { IssueState::Open };
    let labels = v.get("labels").and_then(Value::as_array).map(|a| a.iter().filter_map(|l| l.get("name").and_then(Value::as_str).map(ToString::to_string)).collect()).unwrap_or_default();
    Some(IssueSummary {
        tracker_kind: "github".to_string(),
        identifier: format!("#{number}"),
        title: v.get("title").and_then(Value::as_str).unwrap_or_default().to_string(),
        body: v.get("body").and_then(Value::as_str).unwrap_or_default().to_string(),
        state,
        web_url: v.get("html_url").and_then(Value::as_str).unwrap_or_default().to_string(),
        labels,
    })
}

pub fn parse_check_run_json(v: &Value) -> Option<CiCheckRun> {
    Some(CiCheckRun {
        id: v.get("id")?.as_u64()?.to_string(),
        name: v.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
        status: v.get("status").and_then(Value::as_str).unwrap_or_default().to_string(),
        conclusion: v.get("conclusion").and_then(Value::as_str).map(ToString::to_string),
        details_url: v.get("details_url").and_then(Value::as_str).map(ToString::to_string),
        required: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_and_pr_url_recognition() {
        let drv = GitHubForgeDriver;
        let r = drv.recognize_remote("git@github.com:acme/app.git");
        assert_eq!(r.as_ref().map(|x| x.web_url.as_str()), Some("https://github.com/acme/app"));
        assert!(drv.recognize_remote("https://gitlab.com/acme/app.git").is_none());
        let parsed = drv.parse_change_request_url("https://ghes.internal/acme/app/pull/42?diff=1");
        assert_eq!(parsed.map(|(x, n)| (x.host, n)), Some(("ghes.internal".to_string(), 42)));
        assert_eq!(github_api_base_url("github.com"), "https://api.github.com");
        assert_eq!(github_api_base_url("corp.ghe.com"), "https://api.corp.ghe.com");
        assert_eq!(github_api_base_url("git.acme.dev"), "https://git.acme.dev/api/v3");
    }

    #[test]
    fn quota_reserves_ten_percent_for_interactive() {
        let quota = GitHubQuota::new();
        quota.observe("github.com", "fp", &[
            ("x-ratelimit-resource", "core"), ("x-ratelimit-limit", "5000"),
            ("x-ratelimit-remaining", "400"), ("x-ratelimit-reset", "100"),
        ]);
        assert!(quota.admit("github.com", "core", "fp", false, 50_000).is_err());
        assert!(quota.admit("github.com", "core", "fp", true, 50_000).is_ok());
        assert!(quota.admit("github.com", "core", "fp", false, 100_000).is_ok());
    }

    #[test]
    fn credential_priority_and_enterprise_env_scoping() {
        let mut env = HashMap::new();
        env.insert("GH_TOKEN".to_string(), "env_tok".to_string());
        env.insert("GH_HOST".to_string(), "ghes.acme.dev".to_string());
        env.insert("GH_ENTERPRISE_TOKEN".to_string(), "ent_tok".to_string());
        let c1 = GitHubCredentialResolver::resolve_with_priority("github.com", Some("set"), Some("app"), &env, || Some("cli".into()));
        assert_eq!(c1.ok().map(|c| (c.source, c.token)), Some(("settings".into(), "set".into())));
        let c2 = GitHubCredentialResolver::resolve_with_priority("github.com", None, Some("app"), &env, || Some("cli".into()));
        assert_eq!(c2.ok().map(|c| c.source), Some("app".into()));
        let c3 = GitHubCredentialResolver::resolve_with_priority("github.com", None, None, &env, || Some("cli".into()));
        assert_eq!(c3.ok().map(|c| (c.source, c.token)), Some(("env".into(), "env_tok".into())));
        let c4 = GitHubCredentialResolver::resolve_with_priority("ghes.acme.dev", None, None, &env, || None);
        assert_eq!(c4.ok().map(|c| c.token), Some("ent_tok".into()));
        let c5 = GitHubCredentialResolver::resolve_with_priority("other.example", None, None, &env, || Some("cli".into()));
        assert_eq!(c5.ok().map(|c| (c.source, c.token)), Some(("gh".into(), "cli".into())));
        assert!(!is_valid_github_hostname("evil.com/path"));
    }

    #[test]
    fn parsers_handle_pr_issue_and_checks() {
        let pr = parse_pr_json(&json!({"number":7,"title":"T","state":"open","draft":true,"head":{"ref":"h","sha":"abc"},"base":{"ref":"main"},"html_url":"u","user":{"login":"me"}}));
        assert_eq!(pr.map(|p| (p.number, p.state, p.head_sha)), Some((7, PullRequestState::Draft, "abc".into())));
        let iss = parse_issue_json(&json!({"number":3,"title":"I","state":"closed","labels":[{"name":"bug"}]}));
        assert_eq!(iss.map(|i| (i.identifier, i.state, i.labels)), Some(("#3".into(), IssueState::Closed, vec!["bug".into()])));
        let chk = parse_check_run_json(&json!({"id":99,"name":"ci","status":"completed","conclusion":"success"}));
        assert_eq!(chk.map(|c| (c.id, c.conclusion)), Some(("99".into(), Some("success".into()))));
    }
}
