use std::collections::HashMap;
use std::time::{Duration, Instant};

use coop_process_guard::{GuardedChild, SpawnSpec};
use parking_lot::Mutex;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue, LOCATION, USER_AGENT};
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;

use crate::core::{
    ForgeDriver, PullRequestCreateRequest, PullRequestState, PullRequestSummary,
    RemoteRepositoryRef, ScmCredential, ScmError,
};

pub const GITCAFE_KIND: &str = "gitcafe";
pub const GITCAFE_HOSTS: &[&str] = &["git.cafe", "staging.git.cafe"];
pub const GITCAFE_TIMEOUT: Duration = Duration::from_secs(30);
pub const GITCAFE_MAX_REDIRECTS: usize = 3;
pub const GITCAFE_TOKEN_TTL: Duration = Duration::from_secs(300);
pub const GITCAFE_MISSING_TTL: Duration = Duration::from_secs(10);
pub const GITCAFE_RESPONSE_MAX_BYTES: usize = 8_000_000;
const CAFE_CREDENTIAL_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_HOST: &str = "git.cafe";

#[derive(Debug, Default, Clone, Copy)]
pub struct GitCafeForgeDriver;

impl ForgeDriver for GitCafeForgeDriver {
    fn kind(&self) -> &'static str { GITCAFE_KIND }
    fn display_name(&self) -> &'static str { "GitCafe" }
    fn recognize_remote(&self, url: &str) -> Option<RemoteRepositoryRef> { parse_gitcafe_remote(url) }
    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> { parse_gitcafe_pr_url(url) }
    fn supports_issues(&self) -> bool { false }
}

pub fn normalize_gitcafe_host(host: &str) -> Option<&'static str> {
    let lower = host.trim().to_ascii_lowercase();
    GITCAFE_HOSTS.iter().copied().find(|c| *c == lower)
}

fn split_remote(remote_url: &str) -> Option<(&'static str, String)> {
    let trimmed = remote_url.trim();
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ssh://"))
    {
        let (authority, path) = rest.split_once('/')?;
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = host_port.split_once(':').map_or(host_port, |(h, _)| h);
        let path = path.split(['?', '#']).next().unwrap_or(path).trim_matches('/');
        return Some((normalize_gitcafe_host(host)?, path.to_string()));
    }
    let (left, path) = trimmed.split_once(':')?;
    if left.contains('/') {
        return None;
    }
    let host = left.rsplit_once('@').map_or(left, |(_, h)| h);
    Some((normalize_gitcafe_host(host)?, path.trim_matches('/').to_string()))
}

fn parse_repo_path(path: &str) -> Option<(String, String)> {
    let cleaned = path.trim().trim_matches('/').trim_end_matches(".git").trim_matches('/');
    let (owner, repo) = cleaned.split_once('/')?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    let valid = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    (valid(owner) && valid(repo)).then(|| (owner.to_string(), repo.to_string()))
}

pub fn parse_gitcafe_remote(remote_url: &str) -> Option<RemoteRepositoryRef> {
    let (host, path) = split_remote(remote_url)?;
    let (owner, repo) = parse_repo_path(&path)?;
    let full = format!("{owner}/{repo}");
    Some(RemoteRepositoryRef {
        forge_kind: GITCAFE_KIND.into(),
        host: host.into(),
        owner,
        repo,
        project: Some(full.clone()),
        web_url: format!("https://{host}/{full}"),
    })
}

pub fn parse_gitcafe_pr_url(url: &str) -> Option<(RemoteRepositoryRef, u64)> {
    let (host, path) = split_remote(url)?;
    let (repo_path, tail) = path
        .split_once("/pulls/")
        .or_else(|| path.split_once("/pull/"))?;
    let (owner, repo) = parse_repo_path(repo_path)?;
    let num = tail.split(['/', '?', '#']).next()?.parse::<u64>().ok()?;
    let full = format!("{owner}/{repo}");
    Some((
        RemoteRepositoryRef {
            forge_kind: GITCAFE_KIND.into(),
            host: host.into(),
            owner,
            repo,
            project: Some(full.clone()),
            web_url: format!("https://{host}/{full}"),
        },
        num,
    ))
}

#[derive(Clone)]
struct CachedCredential {
    value: Option<ScmCredential>,
    expires_at: Instant,
}

#[derive(Default)]
pub struct GitCafeCredentialCache {
    entries: Mutex<HashMap<String, CachedCredential>>,
}

impl GitCafeCredentialCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn key(host_or_origin: &str) -> String {
        let trimmed = host_or_origin.trim();
        if trimmed.contains("://")
            && let Ok(parsed) = Url::parse(trimmed)
            && let Some(h) = parsed.host_str()
        {
            return h.to_ascii_lowercase();
        }
        trimmed.to_ascii_lowercase()
    }

    pub fn get_fresh(&self, host: &str, now: Instant) -> Option<Option<ScmCredential>> {
        let key = Self::key(host);
        let guard = self.entries.lock();
        let entry = guard.get(&key)?;
        (now < entry.expires_at).then(|| entry.value.clone())
    }

    pub fn store_hit(&self, host: &str, cred: ScmCredential, now: Instant) {
        self.entries.lock().insert(
            Self::key(host),
            CachedCredential { value: Some(cred), expires_at: now + GITCAFE_TOKEN_TTL },
        );
    }

    pub fn store_miss(&self, host: &str, now: Instant) {
        self.entries.lock().insert(
            Self::key(host),
            CachedCredential { value: None, expires_at: now + GITCAFE_MISSING_TTL },
        );
    }

    pub fn invalidate(&self, host: &str) {
        self.entries.lock().remove(&Self::key(host));
    }
}

pub fn environment_token(host: &str, cafe_host: Option<&str>, cafe_token: Option<&str>) -> Option<String> {
    let configured = cafe_host.map(str::trim).filter(|s| !s.is_empty());
    let parsed_host = match configured {
        Some(raw) => {
            let full = if raw.contains("://") { raw.to_string() } else { format!("https://{raw}") };
            Url::parse(&full).ok()?.host_str()?.to_ascii_lowercase()
        }
        None => DEFAULT_HOST.to_string(),
    };
    if parsed_host != host.trim().to_ascii_lowercase() {
        return None;
    }
    cafe_token.map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
}

pub fn parse_cafe_credential_password(output: &str) -> Option<String> {
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("password=") {
            let tok = rest.trim();
            if !tok.is_empty() {
                return Some(tok.to_string());
            }
        }
    }
    None
}

pub async fn fetch_cafe_cli_credential(host: &str) -> Result<ScmCredential, ScmError> {
    let normalized = normalize_gitcafe_host(host).ok_or_else(|| ScmError::InvalidInput {
        forge: GITCAFE_KIND.into(),
        reason: "unsupported GitCafe host".into(),
    })?;
    let spec = SpawnSpec {
        program: "cafe".into(),
        args: ["auth", "http", "credential", "--host", &format!("https://{normalized}/api"), "get"]
            .into_iter().map(Into::into).collect(),
        cwd: None, env_clear: false,
        envs: vec![("CAFE_NO_UPDATE_CHECK".into(), "1".into())],
        kill_on_parent_death: true, hide_window: true, extra_pipes: 0,
    };
    let mut child = GuardedChild::spawn(spec).map_err(|e| ScmError::AuthRequired {
        forge: GITCAFE_KIND.into(),
        reason: format!("failed to spawn cafe CLI: {e}"),
    })?;
    if let Some(stdin) = child.take_stdin() {
        let mut stdin = stdin;
        let payload = format!("protocol=https\nhost={normalized}\n\n");
        let _ = tokio::io::AsyncWriteExt::write_all(&mut stdin, payload.as_bytes()).await;
    }
    let mut stdout = child.take_stdout().ok_or_else(|| ScmError::AuthRequired {
        forge: GITCAFE_KIND.into(), reason: "missing cafe stdout".into(),
    })?;
    let run = async {
        let mut out = String::new();
        stdout.read_to_string(&mut out).await.map_err(|e| ScmError::Transport {
            forge: GITCAFE_KIND.into(), detail: crate::transport_safe_scm_error_value(&e.to_string()),
        })?;
        let status = child.wait().await.map_err(|e| ScmError::Transport {
            forge: GITCAFE_KIND.into(), detail: crate::transport_safe_scm_error_value(&e.to_string()),
        })?;
        if !status.success() {
            return Err(ScmError::AuthRequired { forge: GITCAFE_KIND.into(), reason: "cafe not signed in".into() });
        }
        let token = parse_cafe_credential_password(&out).ok_or_else(|| ScmError::AuthRequired {
            forge: GITCAFE_KIND.into(), reason: "cafe returned no credential".into(),
        })?;
        Ok::<ScmCredential, ScmError>(ScmCredential {
            host: normalized.into(), token, username: None, source: "cafe".into(),
        })
    };
    tokio::time::timeout(CAFE_CREDENTIAL_TIMEOUT, run).await.unwrap_or_else(|_| {
        let _ = child.kill_tree();
        Err(ScmError::Transport { forge: GITCAFE_KIND.into(), detail: "cafe credential timeout".into() })
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCafeStackLayer {
    pub number: u64, pub title: String, pub head_branch: String,
    pub state: PullRequestState, pub is_draft: bool, pub head_sha: Option<String>, pub position: u32,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCafeStack {
    pub id: String, pub number: u64, pub revision: u64,
    pub base: String, pub url: String, pub layers: Vec<GitCafeStackLayer>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitCafePullRequestDetail {
    pub summary: PullRequestSummary, pub version: u64,
    pub merge_route: Option<String>, pub stack: Option<GitCafeStack>,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum RawActor { Local { handle: String }, Github { login: String }, Unavailable {} }
impl RawActor {
    fn handle(&self) -> Option<String> {
        match self { Self::Local { handle } => Some(handle.clone()), Self::Github { login } => Some(login.clone()), Self::Unavailable {} => None }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPull {
    number: u64, title: String, state: String, draft: bool,
    source_branch: String, target_branch: String, author: RawActor,
    #[serde(default)] head_oid: Option<String>, #[serde(default)] version: u64,
    #[serde(default)] description: Option<String>, #[serde(default)] merge_route: Option<String>,
}
#[derive(Deserialize)]
struct RawPullList { items: Vec<RawPull> }
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStackMember {
    pull_request_number: u64, title: String, state: String, draft: bool,
    source_branch: String, #[serde(default)] head_oid: Option<String>, position: u32,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawStack { id: String, number: u64, revision: u64, landing_base: String, members: Vec<RawStackMember> }
#[derive(Deserialize)]
struct RawStackEnvelope { stack: Option<RawStack> }

fn map_state(state: &str, draft: bool) -> PullRequestState {
    match state {
        "merged" => PullRequestState::Merged,
        "closed" => PullRequestState::Closed,
        _ if draft => PullRequestState::Draft,
        _ => PullRequestState::Open,
    }
}

fn to_summary(p: &RawPull, repo: &RemoteRepositoryRef) -> PullRequestSummary {
    let full = repo.project.clone().unwrap_or_else(|| format!("{}/{}", repo.owner, repo.repo));
    PullRequestSummary {
        forge_kind: GITCAFE_KIND.into(),
        number: p.number,
        title: p.title.clone(),
        body: p.description.clone().unwrap_or_default(),
        state: map_state(&p.state, p.draft),
        head_branch: p.source_branch.clone(),
        base_branch: p.target_branch.clone(),
        head_sha: p.head_oid.clone().unwrap_or_default(),
        web_url: format!("https://{}/{full}/pulls/{}", repo.host, p.number),
        author: p.author.handle(),
        checks: Vec::new(),
    }
}

pub fn decode_pull_list(json: &str, repo: &RemoteRepositoryRef) -> Result<Vec<PullRequestSummary>, ScmError> {
    let raw: RawPullList = serde_json::from_str(json).map_err(|e| ScmError::Transport {
        forge: GITCAFE_KIND.into(), detail: format!("invalid pull list JSON: {e}"),
    })?;
    Ok(raw.items.iter().map(|p| to_summary(p, repo)).collect())
}

pub fn decode_pull_detail(json: &str, repo: &RemoteRepositoryRef) -> Result<GitCafePullRequestDetail, ScmError> {
    let raw: RawPull = serde_json::from_str(json).map_err(|e| ScmError::Transport {
        forge: GITCAFE_KIND.into(), detail: format!("invalid pull detail JSON: {e}"),
    })?;
    Ok(GitCafePullRequestDetail {
        summary: to_summary(&raw, repo),
        version: raw.version,
        merge_route: raw.merge_route,
        stack: None,
    })
}

pub fn decode_stack_envelope(json: &str, repo: &RemoteRepositoryRef) -> Result<Option<GitCafeStack>, ScmError> {
    let env: RawStackEnvelope = serde_json::from_str(json).map_err(|e| ScmError::Transport {
        forge: GITCAFE_KIND.into(), detail: format!("invalid stack JSON: {e}"),
    })?;
    let Some(stack) = env.stack else { return Ok(None) };
    let full = repo.project.clone().unwrap_or_else(|| format!("{}/{}", repo.owner, repo.repo));
    let mut layers: Vec<GitCafeStackLayer> = stack
        .members
        .into_iter()
        .map(|m| GitCafeStackLayer {
            number: m.pull_request_number,
            title: m.title,
            head_branch: m.source_branch,
            state: map_state(&m.state, m.draft),
            is_draft: m.draft,
            head_sha: m.head_oid,
            position: m.position,
        })
        .collect();
    layers.sort_by_key(|l| l.position);
    Ok(Some(GitCafeStack {
        id: stack.id,
        number: stack.number,
        revision: stack.revision,
        base: stack.landing_base,
        url: format!("https://{}/{full}/stacks/{}", repo.host, stack.number),
        layers,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectDecision {
    pub url: String,
    pub preserve_body: bool,
    pub strip_auth: bool,
}

pub fn is_method_preserving_redirect(status: u16) -> bool {
    matches!(status, 307 | 308)
}

pub fn resolve_redirect(method: &Method, from_url: &str, status: u16, location: Option<&str>) -> Option<RedirectDecision> {
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let preserve_body = is_method_preserving_redirect(status);
    // Only 307/308 safely replay non-GET/HEAD methods with their original body.
    if !matches!(*method, Method::GET | Method::HEAD) && !preserve_body {
        return None;
    }
    let loc = location?.trim();
    let origin = Url::parse(from_url).ok()?;
    let target = origin.join(loc).ok()?;
    if !matches!(target.scheme(), "http" | "https") {
        return None;
    }
    if !target.username().is_empty() || target.password().is_some() {
        return None;
    }
    let same_origin = origin.scheme() == target.scheme()
        && origin.host_str() == target.host_str()
        && origin.port_or_known_default() == target.port_or_known_default();
    Some(RedirectDecision {
        url: target.to_string(),
        preserve_body,
        strip_auth: !same_origin,
    })
}

pub struct GitCafeClient {
    http: crate::http::ForgeHttp,
    api_origin: String,
    credentials: GitCafeCredentialCache,
}

impl GitCafeClient {
    pub fn new(host_or_origin: &str, timeout: Duration) -> Result<Self, ScmError> {
        let http = crate::http::ForgeHttp::new(GITCAFE_KIND, timeout)?;
        let trimmed = host_or_origin.trim().trim_end_matches('/');
        let api_origin = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            let valid = normalize_gitcafe_host(trimmed).ok_or_else(|| ScmError::InvalidInput {
                forge: GITCAFE_KIND.into(),
                reason: "unsupported GitCafe host".into(),
            })?;
            format!("https://{valid}")
        };
        Ok(Self { http, api_origin, credentials: GitCafeCredentialCache::new() })
    }

    pub fn cache(&self) -> &GitCafeCredentialCache {
        &self.credentials
    }

    pub async fn send_with_redirects(&self, method: Method, path: &str, token: &str, body: Option<&serde_json::Value>) -> Result<String, ScmError> {
        if !path.starts_with('/') {
            return Err(ScmError::InvalidInput {
                forge: GITCAFE_KIND.into(),
                reason: "expected a GitCafe API path".into(),
            });
        }
        let mut url = format!("{}{path}", self.api_origin);
        let mut attach_auth = true;
        let mut current_body = body.cloned();
        let err = |d: String| ScmError::Transport { forge: GITCAFE_KIND.into(), detail: crate::transport_safe_scm_error_value(&d) };
        for hop in 0..=GITCAFE_MAX_REDIRECTS {
            let mut headers = HeaderMap::new();
            headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
            headers.insert(USER_AGENT, HeaderValue::from_static("coop"));
            if attach_auth {
                let auth = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| ScmError::InvalidInput { forge: GITCAFE_KIND.into(), reason: "invalid bearer token".into() })?;
                headers.insert(AUTHORIZATION, auth);
            }
            let mut req = self.http.request(method.clone(), &url).headers(headers);
            if let Some(payload) = &current_body { req = req.json(payload); }
            let resp = req.send().await.map_err(|e| err(e.to_string()))?;
            let status = resp.status();
            let loc = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()).map(str::to_string);
            if let Some(decision) = resolve_redirect(&method, &url, status.as_u16(), loc.as_deref()) {
                if hop == GITCAFE_MAX_REDIRECTS {
                    return Err(err(format!("exceeded {GITCAFE_MAX_REDIRECTS} redirects")));
                }
                if decision.strip_auth { attach_auth = false; }
                if !decision.preserve_body { current_body = None; }
                url = decision.url;
                continue;
            }
            let bytes = resp.bytes().await.map_err(|e| err(e.to_string()))?;
            if bytes.len() > GITCAFE_RESPONSE_MAX_BYTES {
                return Err(err(format!("response exceeded {GITCAFE_RESPONSE_MAX_BYTES} bytes")));
            }
            let text = String::from_utf8(bytes.to_vec()).map_err(|e| err(e.to_string()))?;
            if status.is_success() { return Ok(text); }
            return Err(match status {
                StatusCode::UNAUTHORIZED => { self.credentials.invalidate(&self.api_origin); ScmError::AuthRequired { forge: GITCAFE_KIND.into(), reason: "HTTP 401".into() } }
                StatusCode::NOT_FOUND => ScmError::NotFound { forge: GITCAFE_KIND.into(), resource: crate::http::safe_resource(path) },
                StatusCode::TOO_MANY_REQUESTS => ScmError::RateLimited { forge: GITCAFE_KIND.into(), retry_after_ms: None },
                _ => err(format!("HTTP {status}: {}", crate::transport_safe_scm_error_value(&text))),
            });
        }
        Err(err("redirect loop exhausted".into()))
    }

    pub async fn list_pulls(&self, repo: &RemoteRepositoryRef, token: &str) -> Result<Vec<PullRequestSummary>, ScmError> {
        let path = format!("/api/v1/repos/{}/{}/pulls", repo.owner, repo.repo);
        decode_pull_list(&self.send_with_redirects(Method::GET, &path, token, None).await?, repo)
    }
    pub async fn get_pull(&self, repo: &RemoteRepositoryRef, number: u64, token: &str) -> Result<GitCafePullRequestDetail, ScmError> {
        let path = format!("/api/v1/repos/{}/{}/pulls/{number}", repo.owner, repo.repo);
        let mut detail = decode_pull_detail(&self.send_with_redirects(Method::GET, &path, token, None).await?, repo)?;
        let sp = format!("{path}/stack");
        if let Ok(json) = self.send_with_redirects(Method::GET, &sp, token, None).await { detail.stack = decode_stack_envelope(&json, repo)?; }
        Ok(detail)
    }
    pub async fn create_pull(&self, repo: &RemoteRepositoryRef, req: &PullRequestCreateRequest, token: &str) -> Result<GitCafePullRequestDetail, ScmError> {
        let path = format!("/api/v1/repos/{}/{}/pulls", repo.owner, repo.repo);
        let body = serde_json::json!({"title": req.title, "description": req.body, "sourceBranch": req.head_branch, "targetBranch": req.base_branch, "draft": req.draft});
        decode_pull_detail(&self.send_with_redirects(Method::POST, &path, token, Some(&body)).await?, repo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    #[test]
    fn parses_gitcafe_remotes_and_rejects_other_hosts() {
        let d = GitCafeForgeDriver;
        assert!(!d.supports_issues());
        let r = d.recognize_remote("https://git.cafe/acme/app.git");
        assert_eq!(r.as_ref().map(|x| (x.host.as_str(), x.owner.as_str(), x.repo.as_str())), Some(("git.cafe", "acme", "app")));
        assert!(d.recognize_remote("git@staging.git.cafe:acme/app.git").is_some());
        assert!(d.recognize_remote("https://evil.git.cafe/acme/app.git").is_none());
        let pr = d.parse_change_request_url("https://git.cafe/acme/app/pulls/12?tab=files");
        assert_eq!(pr.map(|(_, n)| n), Some(12));
    }

    #[test]
    fn credential_cache_ttl_and_env_binding() {
        let cache = GitCafeCredentialCache::new();
        let t0 = Instant::now();
        let cred = ScmCredential { host: "git.cafe".into(), token: "tok".into(), username: None, source: "cafe".into() };
        cache.store_hit("git.cafe", cred.clone(), t0);
        assert_eq!(cache.get_fresh("git.cafe", t0 + Duration::from_secs(299)), Some(Some(cred)));
        assert_eq!(cache.get_fresh("git.cafe", t0 + GITCAFE_TOKEN_TTL), None);
        assert_eq!(environment_token("git.cafe", None, Some("abc")), Some("abc".into()));
        assert_eq!(environment_token("staging.git.cafe", None, Some("abc")), None);
        assert_eq!(environment_token("staging.git.cafe", Some("https://staging.git.cafe"), Some("s")), Some("s".into()));
        assert_eq!(parse_cafe_credential_password("username=x\npassword=secret-1\n"), Some("secret-1".into()));
    }

    #[test]
    fn decodes_pull_detail_and_sorted_stack() -> Result<(), ScmError> {
        let repo = parse_gitcafe_remote("https://git.cafe/acme/app.git").ok_or_else(|| ScmError::InvalidInput { forge: "gitcafe".into(), reason: "bad repo".into() })?;
        let pr = decode_pull_detail(r#"{"number":7,"title":"T","state":"open","draft":true,"sourceBranch":"feat","targetBranch":"main","headOid":"aa1","author":{"kind":"github","login":"u"},"version":3,"mergeRoute":"provider"}"#, &repo)?;
        assert_eq!(pr.summary.state, PullRequestState::Draft);
        assert_eq!(pr.merge_route.as_deref(), Some("provider"));
        let stack = decode_stack_envelope(r#"{"stack":{"id":"s1","number":2,"revision":1,"landingBase":"main","members":[{"pullRequestNumber":9,"title":"B","state":"open","draft":false,"sourceBranch":"b","position":2},{"pullRequestNumber":7,"title":"A","state":"open","draft":false,"sourceBranch":"a","position":1}]}}"#, &repo)?;
        let nums: Vec<u64> = stack.map(|s| s.layers.into_iter().map(|l| l.number).collect()).unwrap_or_default();
        assert_eq!(nums, vec![7, 9]);
        Ok(())
    }

    #[test]
    fn manual_redirect_rules_preserve_only_307_308_and_strip_cross_host_auth() {
        assert_eq!(resolve_redirect(&Method::POST, "https://git.cafe/api/x", 302, Some("/api/y")), None);
        assert_eq!(resolve_redirect(&Method::PUT, "https://git.cafe/api/x", 303, Some("/api/y")), None);
        let p307 = resolve_redirect(&Method::POST, "https://git.cafe/api/x", 307, Some("/api/y"));
        assert_eq!(p307, Some(RedirectDecision { url: "https://git.cafe/api/y".into(), preserve_body: true, strip_auth: false }));
        let p308 = resolve_redirect(&Method::PUT, "https://git.cafe/api/x", 308, Some("https://other.example/z"));
        assert_eq!(p308, Some(RedirectDecision { url: "https://other.example/z".into(), preserve_body: true, strip_auth: true }));
        let g302 = resolve_redirect(&Method::GET, "https://git.cafe/api/x", 302, Some("https://other.example/z"));
        assert_eq!(g302, Some(RedirectDecision { url: "https://other.example/z".into(), preserve_body: false, strip_auth: true }));
        assert_eq!(resolve_redirect(&Method::GET, "https://git.cafe/api/x", 302, Some("https://u:p@git.cafe/api/y")), None);
    }

    #[tokio::test]
    async fn live_redirect_strips_auth_cross_origin_and_preserves_307_body() -> Result<(), Box<dyn std::error::Error>> {
        let l2 = TcpListener::bind("127.0.0.1:0").await?;
        let p2 = l2.local_addr()?.port();
        let l1 = TcpListener::bind("127.0.0.1:0").await?;
        let p1 = l1.local_addr()?.port();
        let srv1 = tokio::spawn(async move {
            let Ok((mut s, _)) = l1.accept().await else { return String::new() };
            let mut buf = [0_u8; 2048];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let resp = format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{p2}/target\r\nContent-Length: 0\r\n\r\n");
            let _ = s.write_all(resp.as_bytes()).await;
            req
        });
        let srv2 = tokio::spawn(async move {
            let Ok((mut s, _)) = l2.accept().await else { return String::new() };
            let mut buf = [0_u8; 2048];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
            req
        });
        let client = GitCafeClient::new(&format!("http://127.0.0.1:{p1}"), Duration::from_secs(5))?;
        let body = serde_json::json!({"hello":"world"});
        let res = client.send_with_redirects(Method::POST, "/api/start", "secret-tok", Some(&body)).await?;
        assert_eq!(res, "ok");
        let r1 = srv1.await?.to_ascii_lowercase();
        let r2 = srv2.await?.to_ascii_lowercase();
        assert!(r1.contains("authorization: bearer secret-tok"));
        assert!(!r2.contains("authorization:"));
        assert!(r2.contains("\"hello\":\"world\""));
        Ok(())
    }
}
