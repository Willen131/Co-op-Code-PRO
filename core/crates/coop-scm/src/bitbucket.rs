use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use reqwest::header::{AUTHORIZATION, ACCEPT, CONTENT_TYPE, LOCATION, RETRY_AFTER};
use reqwest::Method;
use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::core::{
    CiCheckRun, ForgeDriver, PullRequestCreateRequest, PullRequestMergeRequest, PullRequestState,
    PullRequestSummary, RemoteRepositoryRef, ScmError,
};

pub const BITBUCKET_FORGE_KIND: &str = "bitbucket";
pub const DEFAULT_API_BASE_URL: &str = "https://api.bitbucket.org/2.0";
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 3;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub const MAX_CONCURRENCY: usize = 4;
pub const MAX_PAGE_SIZE: usize = 50;
pub const MAX_LIST_PAGES: usize = 10;

pub const ENV_ACCESS_TOKEN: &str = "COOP_CODE_BITBUCKET_ACCESS_TOKEN";
pub const ENV_EMAIL: &str = "COOP_CODE_BITBUCKET_EMAIL";
pub const ENV_API_TOKEN: &str = "COOP_CODE_BITBUCKET_API_TOKEN";

pub struct BitbucketForgeDriver;

impl ForgeDriver for BitbucketForgeDriver {
    fn kind(&self) -> &'static str { BITBUCKET_FORGE_KIND }
    fn display_name(&self) -> &'static str { "Bitbucket" }
    fn recognize_remote(&self, remote_url: &str) -> Option<RemoteRepositoryRef> {
        parse_bitbucket_remote(remote_url)
    }
    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> {
        parse_bitbucket_pr_url(url)
    }
    fn supports_issues(&self) -> bool { false }
}

fn transport_err(detail: impl Into<String>) -> ScmError {
    ScmError::Transport { forge: BITBUCKET_FORGE_KIND.to_string(), detail: detail.into() }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn strip_qf(s: &str) -> &str { &s[..s.find(['?', '#']).unwrap_or(s.len())] }

fn extract_origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let scheme_lc = scheme.to_ascii_lowercase();
    if scheme_lc != "https" && scheme_lc != "http" { return None; }
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    if host_port.is_empty() { return None; }
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if !h.contains(']') && p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p)),
        _ => (host_port, None),
    };
    let host_lc = host.to_ascii_lowercase();
    let default_port = if scheme_lc == "https" { "443" } else { "80" };
    match port.filter(|p| !p.is_empty() && *p != default_port) {
        Some(p) => Some(format!("{scheme_lc}://{host_lc}:{p}")),
        None => Some(format!("{scheme_lc}://{host_lc}")),
    }
}

pub fn is_bitbucket_cloud_host(host: &str) -> bool {
    let lc = host.trim().to_ascii_lowercase();
    lc == "bitbucket.org" || lc.ends_with(".bitbucket.org")
}

pub fn validate_same_origin(base_url: &str, candidate: &str) -> Result<String, ScmError> {
    let base_trimmed = base_url.trim_end_matches('/');
    let base_origin = extract_origin(base_trimmed)
        .ok_or_else(|| transport_err("invalid Bitbucket API base URL"))?;
    let cand = candidate.trim();
    if cand.starts_with('/') && !cand.starts_with("//") {
        return Ok(format!("{base_origin}{cand}"));
    }
    if !cand.contains("://") && !cand.starts_with("//") {
        return Ok(format!("{base_trimmed}/{cand}"));
    }
    let cand_origin = extract_origin(cand).ok_or_else(|| ScmError::InvalidInput {
        forge: BITBUCKET_FORGE_KIND.into(),
        reason: "unreadable Bitbucket redirect or pagination URL".into(),
    })?;
    if cand_origin != base_origin {
        return Err(ScmError::AuthRequired {
            forge: BITBUCKET_FORGE_KIND.into(),
            reason: format!("refusing cross-origin URL outside {base_origin}"),
        });
    }
    Ok(cand.to_string())
}

fn parse_workspace_repo(path: &str) -> Option<(String, String)> {
    let trimmed = path.trim().trim_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let mut parts = trimmed.split('/').filter(|p| !p.is_empty());
    let workspace = parts.next()?;
    let repo = parts.next()?;
    if parts.next().is_some() { return None; }
    Some((workspace.to_string(), repo.to_string()))
}

pub fn parse_bitbucket_remote(remote_url: &str) -> Option<RemoteRepositoryRef> {
    let trimmed = strip_qf(remote_url.trim());
    let (host, path) = if let Some(after_at) = trimmed.strip_prefix("git@").filter(|_| !trimmed.starts_with("ssh://")) {
        let (h, p) = after_at.split_once(':')?;
        (h.to_ascii_lowercase(), p.to_string())
    } else {
        let rest = trimmed.strip_prefix("https://").or_else(|| trimmed.strip_prefix("http://")).or_else(|| trimmed.strip_prefix("ssh://"))?;
        let (authority, p) = rest.split_once('/')?;
        let h = authority.rsplit('@').next()?.split(':').next()?.to_ascii_lowercase();
        (h, p.to_string())
    };
    if !is_bitbucket_cloud_host(&host) { return None; }
    let (workspace, repo) = parse_workspace_repo(&path)?;
    Some(RemoteRepositoryRef {
        forge_kind: BITBUCKET_FORGE_KIND.into(),
        host: "bitbucket.org".into(),
        owner: workspace.clone(),
        repo: repo.clone(),
        project: None,
        web_url: format!("https://bitbucket.org/{workspace}/{repo}"),
    })
}

pub fn parse_bitbucket_pr_url(url: &str) -> Option<(RemoteRepositoryRef, u64)> {
    let (repo_part, pr_part) = strip_qf(url.trim()).rsplit_once("/pull-requests/")?;
    let id = pr_part.split('/').next()?.parse::<u64>().ok().filter(|n| *n > 0)?;
    Some((parse_bitbucket_remote(repo_part)?, id))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BitbucketCredential {
    AccessToken(String),
    ApiToken { email: String, api_token: String },
}

pub fn is_header_safe(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn credential_from(access: &str, email: &str, api_token: &str) -> Option<BitbucketCredential> {
    if is_header_safe(access) {
        return Some(BitbucketCredential::AccessToken(access.to_string()));
    }
    if is_header_safe(email) && is_header_safe(api_token) {
        return Some(BitbucketCredential::ApiToken {
            email: email.to_string(),
            api_token: api_token.to_string(),
        });
    }
    None
}

pub fn resolve_credential(
    settings_access_token: Option<&str>,
    settings_email: Option<&str>,
    settings_api_token: Option<&str>,
    env_access_token: Option<&str>,
    env_email: Option<&str>,
    env_api_token: Option<&str>,
) -> Option<BitbucketCredential> {
    credential_from(
        settings_access_token.unwrap_or(""),
        settings_email.unwrap_or(""),
        settings_api_token.unwrap_or(""),
    )
    .or_else(|| {
        credential_from(
            env_access_token.unwrap_or(""),
            env_email.unwrap_or(""),
            env_api_token.unwrap_or(""),
        )
    })
}

pub fn resolve_credential_from_env(settings: Option<BitbucketCredential>) -> Option<BitbucketCredential> {
    if settings.is_some() { return settings; }
    let access = std::env::var(ENV_ACCESS_TOKEN).ok();
    let email = std::env::var(ENV_EMAIL).ok();
    let api_token = std::env::var(ENV_API_TOKEN).ok();
    credential_from(
        access.as_deref().unwrap_or(""),
        email.as_deref().unwrap_or(""),
        api_token.as_deref().unwrap_or(""),
    )
}

pub fn authorization_header(credential: &BitbucketCredential) -> String {
    match credential {
        BitbucketCredential::AccessToken(token) => format!("Bearer {token}"),
        BitbucketCredential::ApiToken { email, api_token } => {
            let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{email}:{api_token}"));
            format!("Basic {encoded}")
        }
    }
}

pub fn merge_strategy_for(method: &str) -> &'static str {
    match method.trim().to_ascii_lowercase().as_str() {
        "squash" => "squash",
        "rebase" | "rebasemerge" | "rebase_fast_forward" => "rebase_fast_forward",
        _ => "merge_commit",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitbucketPage<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for key in path { cur = cur.get(*key)?; }
    cur.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn pr_from_value(v: &Value) -> Option<PullRequestSummary> {
    let number = v.get("id")?.as_u64()?;
    let title = v.get("title")?.as_str()?.to_string();
    let head_branch = str_at(v, &["source", "branch", "name"])?.to_string();
    let base_branch = str_at(v, &["destination", "branch", "name"])?.to_string();
    let web_url = str_at(v, &["links", "html", "href"])?.to_string();
    let is_draft = v.get("draft").and_then(Value::as_bool).unwrap_or(false);
    let state = match str_at(v, &["state"]).map(str::to_ascii_uppercase).as_deref() {
        Some("MERGED") => PullRequestState::Merged,
        Some("DECLINED" | "SUPERSEDED") => PullRequestState::Closed,
        _ if is_draft => PullRequestState::Draft,
        _ => PullRequestState::Open,
    };
    let author = str_at(v, &["author", "nickname"])
        .or_else(|| str_at(v, &["author", "display_name"]))
        .map(str::to_string);
    Some(PullRequestSummary {
        forge_kind: BITBUCKET_FORGE_KIND.into(),
        number,
        title,
        body: v.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
        state,
        head_branch,
        base_branch,
        head_sha: str_at(v, &["source", "commit", "hash"]).unwrap_or_default().to_string(),
        web_url,
        author,
        checks: Vec::new(),
    })
}

pub fn decode_pr_json(raw: &str) -> Result<PullRequestSummary, ScmError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| transport_err(format!("invalid PR JSON: {e}")))?;
    pr_from_value(&v).ok_or_else(|| transport_err("missing required fields in Bitbucket PR JSON"))
}

pub fn decode_pr_page_json(raw: &str) -> Result<BitbucketPage<PullRequestSummary>, ScmError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| transport_err(format!("invalid PR page JSON: {e}")))?;
    let arr = v.get("values").and_then(Value::as_array)
        .ok_or_else(|| transport_err("expected values array in Bitbucket PR page"))?;
    Ok(BitbucketPage {
        items: arr.iter().filter_map(pr_from_value).collect(),
        next: str_at(&v, &["next"]).map(str::to_string),
    })
}

pub fn map_build_status(raw: &str) -> (&'static str, Option<&'static str>) {
    match raw.trim().to_ascii_uppercase().as_str() {
        "SUCCESSFUL" => ("completed", Some("success")),
        "FAILED" => ("completed", Some("failure")),
        "STOPPED" => ("completed", Some("cancelled")),
        "INPROGRESS" => ("in_progress", None),
        _ => ("completed", Some("neutral")),
    }
}

pub fn decode_statuses_page_json(raw: &str) -> Result<BitbucketPage<CiCheckRun>, ScmError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| transport_err(format!("invalid status page JSON: {e}")))?;
    let arr = v.get("values").and_then(Value::as_array)
        .ok_or_else(|| transport_err("expected values array in Bitbucket statuses page"))?;
    let mut ordered: Vec<(String, CiCheckRun)> = Vec::new();
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    for entry in arr {
        let key = str_at(entry, &["key"]);
        let name = str_at(entry, &["name"]).or(key);
        let Some(name) = name else { continue; };
        let id = key.unwrap_or(name).to_string();
        let (status, conclusion) = map_build_status(str_at(entry, &["state"]).unwrap_or(""));
        let run = CiCheckRun {
            id: id.clone(),
            name: name.to_string(),
            status: status.into(),
            conclusion: conclusion.map(str::to_string),
            details_url: str_at(entry, &["url"]).map(str::to_string),
            required: false,
        };
        if let Some(idx) = index_by_key.get(&id).copied() {
            ordered[idx].1 = run;
        } else {
            index_by_key.insert(id.clone(), ordered.len());
            ordered.push((id, run));
        }
    }
    Ok(BitbucketPage {
        items: ordered.into_iter().map(|(_, run)| run).collect(),
        next: str_at(&v, &["next"]).map(str::to_string),
    })
}

pub struct BitbucketClient {
    base_url: String,
    client: reqwest::Client,
    credential: Option<BitbucketCredential>,
    slots: Arc<Semaphore>,
}

impl BitbucketClient {
    pub fn new(base_url: Option<&str>, credential: Option<BitbucketCredential>) -> Result<Self, ScmError> {
        let base = base_url.unwrap_or(DEFAULT_API_BASE_URL).trim_end_matches('/').to_string();
        if extract_origin(&base).is_none() {
            return Err(ScmError::InvalidInput { forge: BITBUCKET_FORGE_KIND.into(), reason: "invalid Bitbucket API base URL".into() });
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| transport_err(e.to_string()))?;
        Ok(Self { base_url: base, client, credential, slots: Arc::new(Semaphore::new(MAX_CONCURRENCY)) })
    }

    fn repo_path(workspace: &str, repo: &str) -> String {
        format!("/repositories/{}/{}", percent_encode(workspace), percent_encode(repo))
    }

    fn api_url(&self, path: &str) -> String {
        if path.contains("://") { path.to_string() } else { format!("{}{path}", self.base_url) }
    }

    async fn send_raw(&self, method: Method, url: &str, body: Option<&str>, max_bytes: usize) -> Result<(String, bool), ScmError> {
        let _permit = self.slots.acquire().await.map_err(|_| transport_err("semaphore closed"))?;
        let mut current_url = validate_same_origin(&self.base_url, &self.api_url(url))?;
        let mut current_method = method;
        let mut current_body = body.map(str::to_string);
        for hop in 0..=MAX_REDIRECTS {
            let mut req = self.client.request(current_method.clone(), &current_url).header(ACCEPT, "application/json");
            if let Some(cred) = &self.credential { req = req.header(AUTHORIZATION, authorization_header(cred)); }
            if let Some(payload) = &current_body {
                req = req.header(CONTENT_TYPE, "application/json").body(payload.clone());
            }
            let mut resp = req.send().await.map_err(|e| transport_err(e.to_string()))?;
            let status = resp.status().as_u16();
            if (300..400).contains(&status) {
                if hop >= MAX_REDIRECTS { return Err(transport_err("exceeded maximum redirects (3)")); }
                let loc = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()).ok_or_else(|| transport_err("redirect missing Location header"))?;
                current_url = validate_same_origin(&self.base_url, loc)?;
                if matches!(status, 301..=303) { current_method = Method::GET; current_body = None; }
                continue;
            }
            if status == 401 || status == 403 {
                return Err(ScmError::AuthRequired { forge: BITBUCKET_FORGE_KIND.into(), reason: format!("Bitbucket HTTP {status}") });
            }
            if status == 404 { return Err(ScmError::NotFound { forge: BITBUCKET_FORGE_KIND.into(), resource: current_url }); }
            if status == 429 {
                let retry_after_ms = resp.headers().get(RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<u64>().ok()).map(|s| s.saturating_mul(1000));
                return Err(ScmError::RateLimited { forge: BITBUCKET_FORGE_KIND.into(), retry_after_ms });
            }
            if !(200..300).contains(&status) { return Err(transport_err(format!("Bitbucket HTTP {status}"))); }
            let mut buf = Vec::new();
            let mut truncated = false;
            while let Some(chunk) = resp.chunk().await.map_err(|e| transport_err(e.to_string()))? {
                if buf.len().saturating_add(chunk.len()) > max_bytes {
                    let keep = max_bytes.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..keep]);
                    truncated = true;
                    break;
                }
                buf.extend_from_slice(&chunk);
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            return Ok((text, truncated));
        }
        Err(transport_err("redirect loop exhausted"))
    }

    pub async fn list_pull_requests(&self, workspace: &str, repo: &str, state: &str, limit: usize) -> Result<Vec<PullRequestSummary>, ScmError> {
        let mut url = format!("{}/pullrequests?state={}&pagelen={MAX_PAGE_SIZE}&sort=-updated_on&fields=%2Bvalues.reviewers", Self::repo_path(workspace, repo), percent_encode(state));
        let mut out = Vec::new();
        for _ in 0..MAX_LIST_PAGES {
            let (body, _) = self.send_raw(Method::GET, &url, None, MAX_RESPONSE_BYTES).await?;
            let page = decode_pr_page_json(&body)?;
            out.extend(page.items);
            if out.len() >= limit { out.truncate(limit); break; }
            match page.next { Some(next) => url = validate_same_origin(&self.base_url, &next)?, None => break }
        }
        Ok(out)
    }

    pub async fn get_pull_request(&self, workspace: &str, repo: &str, id: u64) -> Result<PullRequestSummary, ScmError> {
        let (body, _) = self.send_raw(Method::GET, &format!("{}/pullrequests/{id}?fields=%2Bclosed_on", Self::repo_path(workspace, repo)), None, MAX_RESPONSE_BYTES).await?;
        decode_pr_json(&body)
    }

    pub async fn get_pull_request_diff(&self, workspace: &str, repo: &str, id: u64) -> Result<(String, bool), ScmError> {
        self.send_raw(Method::GET, &format!("{}/pullrequests/{id}/diff", Self::repo_path(workspace, repo)), None, MAX_RESPONSE_BYTES).await
    }

    pub async fn create_pull_request(&self, workspace: &str, repo: &str, req: &PullRequestCreateRequest) -> Result<PullRequestSummary, ScmError> {
        let payload = json!({"title": req.title, "description": req.body, "source": {"branch": {"name": req.head_branch}}, "destination": {"branch": {"name": req.base_branch}}}).to_string();
        let (body, _) = self.send_raw(Method::POST, &format!("{}/pullrequests", Self::repo_path(workspace, repo)), Some(&payload), MAX_RESPONSE_BYTES).await?;
        decode_pr_json(&body)
    }

    pub async fn comment_on_pull_request(&self, workspace: &str, repo: &str, id: u64, text: &str) -> Result<(), ScmError> {
        let payload = json!({"content": {"raw": text}}).to_string();
        self.send_raw(Method::POST, &format!("{}/pullrequests/{id}/comments", Self::repo_path(workspace, repo)), Some(&payload), MAX_RESPONSE_BYTES).await?;
        Ok(())
    }

    pub async fn approve_pull_request(&self, workspace: &str, repo: &str, id: u64) -> Result<(), ScmError> {
        self.send_raw(Method::POST, &format!("{}/pullrequests/{id}/approve", Self::repo_path(workspace, repo)), None, MAX_RESPONSE_BYTES).await?;
        Ok(())
    }

    pub async fn merge_pull_request(&self, workspace: &str, repo: &str, req: &PullRequestMergeRequest) -> Result<Option<PullRequestSummary>, ScmError> {
        let payload = json!({"merge_strategy": merge_strategy_for(&req.method)}).to_string();
        let (body, _) = self.send_raw(Method::POST, &format!("{}/pullrequests/{}/merge", Self::repo_path(workspace, repo), req.number), Some(&payload), MAX_RESPONSE_BYTES).await?;
        Ok(decode_pr_json(&body).ok())
    }

    pub async fn list_build_statuses(&self, workspace: &str, repo: &str, id: u64) -> Result<Vec<CiCheckRun>, ScmError> {
        let mut url = format!("{}/pullrequests/{id}/statuses?pagelen={MAX_PAGE_SIZE}", Self::repo_path(workspace, repo));
        let mut out = Vec::new();
        for _ in 0..MAX_LIST_PAGES {
            let (body, _) = self.send_raw(Method::GET, &url, None, MAX_RESPONSE_BYTES).await?;
            let page = decode_statuses_page_json(&body)?;
            out.extend(page.items);
            match page.next { Some(next) => url = validate_same_origin(&self.base_url, &next)?, None => break }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn recognizes_bitbucket_cloud_remotes_and_pr_urls() -> TestResult {
        let driver = BitbucketForgeDriver;
        assert_eq!(driver.kind(), "bitbucket");
        assert!(!driver.supports_issues());

        let https = driver.recognize_remote("https://bitbucket.org/acme/widget.git")
            .ok_or("missing https remote")?;
        assert_eq!((https.host.as_str(), https.owner.as_str(), https.repo.as_str()), ("bitbucket.org", "acme", "widget"));

        let ssh = driver.recognize_remote("git@bitbucket.org:acme/widget.git")
            .ok_or("missing scp ssh remote")?;
        assert_eq!(ssh.owner, "acme");

        let alt = driver.recognize_remote("ssh://git@altssh.bitbucket.org:443/acme/widget.git")
            .ok_or("missing altssh remote")?;
        assert_eq!(alt.repo, "widget");

        assert!(driver.recognize_remote("https://bitbucket.internal.example/acme/widget").is_none());

        let (repo, pr_id) = driver.parse_change_request_url("https://bitbucket.org/acme/widget/pull-requests/12/diff")
            .ok_or("failed pr url")?;
        assert_eq!((repo.repo.as_str(), pr_id), ("widget", 12));
        Ok(())
    }

    #[test]
    fn enforces_same_origin_host_guard_and_limits() -> TestResult {
        assert_eq!(MAX_CONCURRENCY, 4);
        assert_eq!(MAX_RESPONSE_BYTES, 8 * 1024 * 1024);
        assert_eq!(MAX_REDIRECTS, 3);
        assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(30));

        assert_eq!(
            validate_same_origin(DEFAULT_API_BASE_URL, "https://api.bitbucket.org/2.0/repositories/a/b/pullrequests?page=2")?,
            "https://api.bitbucket.org/2.0/repositories/a/b/pullrequests?page=2"
        );
        assert_eq!(
            validate_same_origin(DEFAULT_API_BASE_URL, "/2.0/repositories/a/b")?,
            "https://api.bitbucket.org/2.0/repositories/a/b"
        );
        assert!(validate_same_origin(DEFAULT_API_BASE_URL, "https://evil.example/2.0/repositories/a/b").is_err());
        assert!(validate_same_origin(DEFAULT_API_BASE_URL, "http://api.bitbucket.org/2.0/repositories/a/b").is_err());
        assert!(validate_same_origin(DEFAULT_API_BASE_URL, "https://api.bitbucket.org:8443/2.0/a").is_err());
        Ok(())
    }

    #[test]
    fn resolves_credentials_and_builds_auth_headers() {
        let from_settings = resolve_credential(Some("tok-s"), None, None, Some("tok-e"), None, None);
        assert_eq!(from_settings, Some(BitbucketCredential::AccessToken("tok-s".into())));
        if let Some(cred) = from_settings {
            assert_eq!(authorization_header(&cred), "Bearer tok-s");
        }

        let from_env_basic = resolve_credential(Some("bad\ntok"), None, None, None, Some("a@b.com"), Some("api123"));
        assert_eq!(from_env_basic, Some(BitbucketCredential::ApiToken { email: "a@b.com".into(), api_token: "api123".into() }));
        if let Some(cred) = from_env_basic {
            assert_eq!(authorization_header(&cred), "Basic YUBiLmNvbTphcGkxMjM=");
        }

        assert!(resolve_credential(None, Some("only@email"), None, None, None, None).is_none());
        assert_eq!(merge_strategy_for("squash"), "squash");
        assert_eq!(merge_strategy_for("rebase"), "rebase_fast_forward");
        assert_eq!(merge_strategy_for("merge"), "merge_commit");
    }

    #[test]
    fn decodes_v2_pr_pagination_and_pipelines_statuses() -> TestResult {
        let page = decode_pr_page_json(r#"{
            "values": [
                {"id": 1, "title": "Draft PR", "state": "OPEN", "draft": true, "source": {"branch": {"name": "feat"}, "commit": {"hash": "111"}}, "destination": {"branch": {"name": "main"}}, "links": {"html": {"href": "https://bitbucket.org/a/b/pull-requests/1"}}},
                {"id": 2, "title": "Merged PR", "state": "MERGED", "source": {"branch": {"name": "fix"}}, "destination": {"branch": {"name": "main"}}, "links": {"html": {"href": "https://bitbucket.org/a/b/pull-requests/2"}}},
                {"id": 3, "title": "Closed PR", "state": "DECLINED", "source": {"branch": {"name": "old"}}, "destination": {"branch": {"name": "main"}}, "links": {"html": {"href": "https://bitbucket.org/a/b/pull-requests/3"}}}
            ],
            "next": "https://api.bitbucket.org/2.0/repositories/a/b/pullrequests?page=2"
        }"#)?;
        assert_eq!(page.items.len(), 3);
        assert_eq!(page.items[0].state, PullRequestState::Draft);
        assert_eq!(page.items[1].state, PullRequestState::Merged);
        assert_eq!(page.items[2].state, PullRequestState::Closed);
        assert_eq!(page.next.as_deref(), Some("https://api.bitbucket.org/2.0/repositories/a/b/pullrequests?page=2"));

        let statuses = decode_statuses_page_json(r#"{
            "values": [
                {"key": "ci", "name": "Build", "state": "FAILED", "url": "https://bitbucket.org/a/b/pipelines/1"},
                {"key": "ci", "name": "Build", "state": "SUCCESSFUL", "url": "https://bitbucket.org/a/b/pipelines/2"},
                {"key": "lint", "name": "Lint", "state": "INPROGRESS"},
                {"key": "e2e", "name": "E2E", "state": "STOPPED"}
            ]
        }"#)?;
        assert_eq!(statuses.items.len(), 3);
        assert_eq!(statuses.items[0].conclusion.as_deref(), Some("success"));
        assert_eq!(statuses.items[1].status, "in_progress");
        assert_eq!(statuses.items[2].conclusion.as_deref(), Some("cancelled"));
        Ok(())
    }
}
