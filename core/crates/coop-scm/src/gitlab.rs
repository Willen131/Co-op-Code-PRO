use std::path::Path;
use std::time::Duration;

use coop_process_guard::{GuardedChild, SpawnSpec};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::core::{
    CiCheckRun, ForgeDriver, IssueCreateRequest, IssueState, IssueSummary,
    PullRequestCreateRequest, PullRequestMergeRequest, PullRequestState, PullRequestSummary,
    RemoteRepositoryRef, ScmError,
};

pub const GITLAB_KIND: &str = "gitlab";
pub const GLAB_TIMEOUT: Duration = Duration::from_secs(30);
// GitLab allows ~1M-char descriptions; glab JSON escaping (`\u003c`) can grow them sixfold.
pub const GLAB_STDOUT_MAX_BYTES: usize = 8_000_000;
pub const GITLAB_MAX_PER_PAGE: u32 = 100;

#[derive(Debug, Default, Clone, Copy)]
pub struct GitLabForgeDriver;

impl ForgeDriver for GitLabForgeDriver {
    fn kind(&self) -> &'static str { GITLAB_KIND }
    fn display_name(&self) -> &'static str { "GitLab" }
    fn recognize_remote(&self, url: &str) -> Option<RemoteRepositoryRef> { parse_gitlab_remote(url, &[]) }
    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> { parse_gitlab_mr_url(url, &[]) }
}

#[derive(Debug, Clone)]
pub struct GitLabSelfHostedDriver { pub hosts: Vec<String> }

impl GitLabSelfHostedDriver {
    pub fn new(hosts: Vec<String>) -> Self { Self { hosts } }
}

impl ForgeDriver for GitLabSelfHostedDriver {
    fn kind(&self) -> &'static str { GITLAB_KIND }
    fn display_name(&self) -> &'static str { "GitLab" }
    fn recognize_remote(&self, url: &str) -> Option<RemoteRepositoryRef> { parse_gitlab_remote(url, &self.hosts) }
    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> { parse_gitlab_mr_url(url, &self.hosts) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitLabAuth { PrivateToken(String), Bearer(String) }

impl GitLabAuth {
    pub fn apply_headers(&self, headers: &mut HeaderMap) -> Result<(), ScmError> {
        let invalid = |msg: &str| ScmError::InvalidInput { forge: GITLAB_KIND.into(), reason: msg.into() };
        match self {
            Self::PrivateToken(t) => {
                headers.insert("PRIVATE-TOKEN", HeaderValue::from_str(t).map_err(|_| invalid("invalid PRIVATE-TOKEN"))?);
            }
            Self::Bearer(t) => {
                headers.insert(AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {t}")).map_err(|_| invalid("invalid Bearer token"))?);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlabOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLabNote {
    pub id: u64,
    pub body: String,
    pub author: Option<String>,
    pub system: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLabMergeRequestUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub state_event: Option<String>,
    pub target_branch: Option<String>,
    pub labels: Option<Vec<String>>,
}

pub fn is_gitlab_host(host: &str, self_hosted: &[String]) -> bool {
    let h = host.trim().to_ascii_lowercase();
    !h.is_empty() && (h == "gitlab.com" || h.starts_with("gitlab.") || h.contains(".gitlab.") || self_hosted.iter().any(|e| e.trim().to_ascii_lowercase() == h))
}

fn split_remote_host_and_path(remote_url: &str) -> Option<(String, String)> {
    let trimmed = remote_url.trim();
    if let Some(rest) = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ssh://"))
    {
        let (authority, path) = rest.split_once('/')?;
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = host_port
            .split_once(':')
            .map_or(host_port, |(h, _)| h)
            .to_ascii_lowercase();
        let path = path
            .split(['?', '#'])
            .next()
            .unwrap_or(path)
            .trim_matches('/')
            .to_string();
        return (!host.is_empty() && !path.is_empty()).then_some((host, path));
    }
    // SCP-style remote: git@gitlab.example.com:group/subgroup/repo.git
    let (left, path) = trimmed.split_once(':')?;
    if left.contains('/') {
        return None;
    }
    let host = left.rsplit_once('@').map_or(left, |(_, h)| h).to_ascii_lowercase();
    let path = path.trim_matches('/').to_string();
    (!host.is_empty() && !path.is_empty()).then_some((host, path))
}

fn build_repo_ref(host: &str, full_path: &str) -> Option<RemoteRepositoryRef> {
    let cleaned = full_path
        .trim_matches('/')
        .trim_end_matches(".git")
        .trim_matches('/');
    let (owner, repo) = cleaned.rsplit_once('/')?;
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    let full = format!("{owner}/{repo}");
    Some(RemoteRepositoryRef {
        forge_kind: GITLAB_KIND.to_string(),
        host: host.to_string(),
        owner: owner.to_string(),
        repo: repo.to_string(),
        project: Some(full.clone()),
        web_url: format!("https://{host}/{full}"),
    })
}

pub fn parse_gitlab_remote(remote_url: &str, self_hosted: &[String]) -> Option<RemoteRepositoryRef> {
    let (host, path) = split_remote_host_and_path(remote_url)?;
    if !is_gitlab_host(&host, self_hosted) {
        return None;
    }
    build_repo_ref(&host, &path)
}

fn parse_gitlab_item_url(
    url: &str,
    self_hosted: &[String],
    marker: &str,
) -> Option<(RemoteRepositoryRef, u64)> {
    let (host, path) = split_remote_host_and_path(url)?;
    if !is_gitlab_host(&host, self_hosted) {
        return None;
    }
    let dash_marker = format!("/-/{marker}/");
    let plain_marker = format!("/{marker}/");
    let (repo_path, tail) = path
        .split_once(&dash_marker)
        .or_else(|| path.split_once(&plain_marker))?;
    let id_str = tail.split(['/', '?', '#']).next()?;
    let id = id_str.parse::<u64>().ok()?;
    Some((build_repo_ref(&host, repo_path)?, id))
}

pub fn parse_gitlab_mr_url(url: &str, self_hosted: &[String]) -> Option<(RemoteRepositoryRef, u64)> {
    parse_gitlab_item_url(url, self_hosted, "merge_requests")
}

pub fn parse_gitlab_issue_url(
    url: &str,
    self_hosted: &[String],
) -> Option<(RemoteRepositoryRef, u64)> {
    parse_gitlab_item_url(url, self_hosted, "issues")
}

pub fn encode_project_path(full_path: &str) -> String {
    let mut out = String::with_capacity(full_path.len() + 8);
    for byte in full_path.trim_matches('/').bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

pub fn read_bounded_bytes(data: &[u8], max_bytes: usize) -> Result<String, ScmError> {
    if data.len() > max_bytes {
        return Err(ScmError::Transport {
            forge: GITLAB_KIND.to_string(),
            detail: format!(
                "output exceeded limit: {} bytes > {} bytes",
                data.len(),
                max_bytes
            ),
        });
    }
    String::from_utf8(data.to_vec()).map_err(|err| ScmError::Transport {
        forge: GITLAB_KIND.to_string(),
        detail: format!("invalid UTF-8 output: {err}"),
    })
}

async fn read_stream_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> Result<Vec<u8>, ScmError> {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let n = reader.read(&mut chunk).await.map_err(|err| ScmError::Transport {
            forge: GITLAB_KIND.to_string(),
            detail: format!("failed reading stream: {err}"),
        })?;
        if n == 0 {
            break;
        }
        if buf.len().saturating_add(n) > max_bytes {
            return Err(ScmError::Transport {
                forge: GITLAB_KIND.to_string(),
                detail: format!("glab output exceeded {max_bytes} byte cap"),
            });
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf)
}

pub async fn run_glab_command(args: &[&str], cwd: Option<&Path>, timeout: Duration, max_bytes: usize) -> Result<GlabOutput, ScmError> {
    let err = |detail: String| ScmError::Transport { forge: GITLAB_KIND.into(), detail };
    let spec = SpawnSpec {
        program: "glab".into(), args: args.iter().map(Into::into).collect(), cwd: cwd.map(Path::to_path_buf),
        env_clear: false, envs: Vec::new(), kill_on_parent_death: true, hide_window: true, extra_pipes: 0,
    };
    let mut child = GuardedChild::spawn(spec).map_err(|e| err(format!("failed to spawn glab: {e}")))?;
    let stdout = child.take_stdout().ok_or_else(|| err("missing glab stdout pipe".into()))?;
    let stderr = child.take_stderr().ok_or_else(|| err("missing glab stderr pipe".into()))?;
    let run = async {
        let (out_res, err_res, status_res) = tokio::join!(
            read_stream_bounded(stdout, max_bytes),
            read_stream_bounded(stderr, max_bytes),
            child.wait()
        );
        let out = read_bounded_bytes(&out_res?, max_bytes)?;
        let err_s = read_bounded_bytes(&err_res?, max_bytes)?;
        let status = status_res.map_err(|e| err(format!("glab wait failed: {e}")))?;
        Ok::<GlabOutput, ScmError>(GlabOutput { stdout: out, stderr: err_s, exit_code: status.code().unwrap_or(-1) })
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(res) => res,
        Err(_) => {
            let _ = child.kill_tree();
            Err(err(format!("glab timed out after {}s", timeout.as_secs())))
        }
    }
}

pub fn decode_glab_auth_status(output: &str) -> Option<(String, String)> {
    let marker = "Logged in to ";
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(marker).or_else(|| {
            trimmed.find(marker).map(|idx| &trimmed[idx + marker.len()..])
        }) {
            let mut parts = rest.split_whitespace();
            let host = parts.next()?.to_string();
            let as_kw = parts.next()?;
            let user = parts.next()?.to_string();
            if as_kw == "as" && !host.is_empty() && !user.is_empty() {
                return Some((host, user));
            }
        }
    }
    None
}

#[derive(Deserialize)]
struct RawUser { username: String }
#[derive(Deserialize)]
struct RawPipeline { id: Option<u64>, status: Option<String>, web_url: Option<String>, source: Option<String> }
#[derive(Deserialize)]
struct RawDiffRefs { head_sha: Option<String> }
#[derive(Deserialize)]
#[serde(untagged)]
enum RawLabel { Name(String), Detail { name: String } }
impl RawLabel {
    fn into_name(self) -> String { match self { Self::Name(n) | Self::Detail { name: n } => n } }
}
#[derive(Deserialize)]
struct RawMergeRequest {
    iid: u64, title: String, web_url: String, source_branch: String, target_branch: String,
    #[serde(default)] description: Option<String>, #[serde(default)] state: Option<String>,
    #[serde(default)] draft: Option<bool>, #[serde(default)] work_in_progress: Option<bool>,
    #[serde(default)] sha: Option<String>, #[serde(default)] author: Option<RawUser>,
    #[serde(default)] head_pipeline: Option<RawPipeline>, #[serde(default)] diff_refs: Option<RawDiffRefs>,
}
#[derive(Deserialize)]
struct RawIssue {
    iid: u64, title: String, web_url: String,
    #[serde(default)] description: Option<String>, #[serde(default)] state: Option<String>,
    #[serde(default)] labels: Option<Vec<RawLabel>>,
}
#[derive(Deserialize)]
struct RawJob {
    id: u64, name: String, status: String,
    #[serde(default)] web_url: Option<String>, #[serde(default)] allow_failure: Option<bool>,
}
#[derive(Deserialize)]
struct RawNote {
    id: u64, #[serde(default)] body: Option<String>,
    #[serde(default)] author: Option<RawUser>, #[serde(default)] system: bool,
}

fn pipeline_to_check(p: RawPipeline) -> CiCheckRun {
    let status = p.status.unwrap_or_else(|| "unknown".into());
    let conclusion = matches!(status.as_str(), "success" | "failed" | "canceled" | "skipped").then(|| status.clone());
    CiCheckRun {
        id: p.id.map_or_else(|| "head".into(), |v| v.to_string()),
        name: p.source.unwrap_or_else(|| "pipeline".into()),
        status, conclusion, details_url: p.web_url, required: false,
    }
}

fn mr_to_summary(raw: RawMergeRequest) -> PullRequestSummary {
    let is_draft = raw.draft.unwrap_or(false) || raw.work_in_progress.unwrap_or(false);
    let state = match raw.state.as_deref().unwrap_or("opened") {
        "merged" => PullRequestState::Merged,
        "closed" => PullRequestState::Closed,
        _ if is_draft => PullRequestState::Draft,
        _ => PullRequestState::Open,
    };
    let head_sha = raw.sha.or_else(|| raw.diff_refs.and_then(|r| r.head_sha)).unwrap_or_default();
    let checks = raw.head_pipeline.map(pipeline_to_check).into_iter().collect();
    PullRequestSummary {
        forge_kind: GITLAB_KIND.into(), number: raw.iid, title: raw.title,
        body: raw.description.unwrap_or_default(), state, head_branch: raw.source_branch,
        base_branch: raw.target_branch, head_sha, web_url: raw.web_url,
        author: raw.author.map(|a| a.username), checks,
    }
}

fn decode_json<T: for<'de> Deserialize<'de>>(json: &str, what: &str) -> Result<T, ScmError> {
    serde_json::from_str(json).map_err(|err| ScmError::Transport {
        forge: GITLAB_KIND.to_string(),
        detail: format!("invalid {what} JSON: {err}"),
    })
}

fn issue_to_summary(raw: RawIssue) -> IssueSummary {
    let state = match raw.state.as_deref().unwrap_or("opened") {
        "closed" => IssueState::Closed,
        _ => IssueState::Open,
    };
    let labels = raw.labels.unwrap_or_default().into_iter().map(RawLabel::into_name).collect();
    IssueSummary {
        tracker_kind: GITLAB_KIND.to_string(),
        identifier: raw.iid.to_string(),
        title: raw.title,
        body: raw.description.unwrap_or_default(),
        state,
        web_url: raw.web_url,
        labels,
    }
}

pub fn decode_merge_request(json: &str) -> Result<PullRequestSummary, ScmError> {
    decode_json::<RawMergeRequest>(json, "merge request").map(mr_to_summary)
}
pub fn decode_merge_request_list(json: &str) -> Result<Vec<PullRequestSummary>, ScmError> {
    decode_json::<Vec<RawMergeRequest>>(json, "merge request list").map(|v| v.into_iter().map(mr_to_summary).collect())
}
pub fn decode_issue(json: &str) -> Result<IssueSummary, ScmError> {
    decode_json::<RawIssue>(json, "issue").map(issue_to_summary)
}
pub fn decode_issue_list(json: &str) -> Result<Vec<IssueSummary>, ScmError> {
    decode_json::<Vec<RawIssue>>(json, "issue list").map(|v| v.into_iter().map(issue_to_summary).collect())
}
pub fn decode_ci_checks(json: &str) -> Result<Vec<CiCheckRun>, ScmError> {
    let jobs: Vec<RawJob> = decode_json(json, "pipeline jobs")?;
    Ok(jobs.into_iter().map(|j| {
        let conclusion = match j.status.as_str() {
            "success" | "failed" | "canceled" | "skipped" => Some(j.status.clone()),
            _ => None,
        };
        CiCheckRun {
            id: j.id.to_string(), name: j.name, status: j.status,
            conclusion, details_url: j.web_url, required: !j.allow_failure.unwrap_or(false),
        }
    }).collect())
}
pub fn decode_note(json: &str) -> Result<GitLabNote, ScmError> {
    let n: RawNote = decode_json(json, "note")?;
    Ok(GitLabNote { id: n.id, body: n.body.unwrap_or_default(), author: n.author.map(|a| a.username), system: n.system })
}

fn map_http_status(status: StatusCode, resource: &str, body: &str) -> ScmError {
    let forge = GITLAB_KIND.to_string();
    match status.as_u16() {
        401 | 403 => ScmError::AuthRequired { forge, reason: format!("HTTP {status} for {resource}") },
        404 => ScmError::NotFound { forge, resource: resource.to_string() },
        429 => ScmError::RateLimited { forge, retry_after_ms: None },
        _ => ScmError::Transport { forge, detail: format!("HTTP {status}: {}", body.chars().take(240).collect::<String>()) },
    }
}

pub struct GitLabClient {
    http: Client,
    api_base: String,
    auth: GitLabAuth,
}

impl GitLabClient {
    pub fn new(host: &str, auth: GitLabAuth, timeout: Duration) -> Result<Self, ScmError> {
        let http = Client::builder().timeout(timeout).build().map_err(|e| ScmError::Transport {
            forge: GITLAB_KIND.to_string(),
            detail: format!("failed to build HTTP client: {e}"),
        })?;
        let trimmed = host.trim().trim_end_matches('/');
        let origin = if trimmed.contains("://") { trimmed.to_string() } else { format!("https://{trimmed}") };
        Ok(Self { http, api_base: format!("{origin}/api/v4"), auth })
    }

    async fn request_text(&self, method: Method, path: &str, body: Option<serde_json::Value>) -> Result<String, ScmError> {
        let mut headers = HeaderMap::new();
        self.auth.apply_headers(&mut headers)?;
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let mut req = self.http.request(method, format!("{}{path}", self.api_base)).headers(headers);
        if let Some(payload) = body { req = req.json(&payload); }
        let resp = req.send().await.map_err(|e| ScmError::Transport { forge: GITLAB_KIND.into(), detail: e.to_string() })?;
        let status = resp.status();
        let bytes = resp.bytes().await.map_err(|e| ScmError::Transport { forge: GITLAB_KIND.into(), detail: e.to_string() })?;
        let text = read_bounded_bytes(&bytes, GLAB_STDOUT_MAX_BYTES)?;
        if !status.is_success() { return Err(map_http_status(status, path, &text)); }
        Ok(text)
    }

    fn proj(project: &str) -> String { format!("/projects/{}", encode_project_path(project)) }

    pub async fn list_merge_requests(&self, project: &str, state: &str) -> Result<Vec<PullRequestSummary>, ScmError> {
        decode_merge_request_list(&self.request_text(Method::GET, &format!("{}/merge_requests?state={state}&per_page={GITLAB_MAX_PER_PAGE}", Self::proj(project)), None).await?)
    }
    pub async fn get_merge_request(&self, project: &str, iid: u64) -> Result<PullRequestSummary, ScmError> {
        decode_merge_request(&self.request_text(Method::GET, &format!("{}/merge_requests/{iid}", Self::proj(project)), None).await?)
    }
    pub async fn create_merge_request(&self, project: &str, req: &PullRequestCreateRequest) -> Result<PullRequestSummary, ScmError> {
        let title = if req.draft && !req.title.starts_with("Draft:") { format!("Draft: {}", req.title) } else { req.title.clone() };
        let body = serde_json::json!({ "source_branch": req.head_branch, "target_branch": req.base_branch, "title": title, "description": req.body });
        decode_merge_request(&self.request_text(Method::POST, &format!("{}/merge_requests", Self::proj(project)), Some(body)).await?)
    }
    pub async fn update_merge_request(&self, project: &str, iid: u64, update: &GitLabMergeRequestUpdate) -> Result<PullRequestSummary, ScmError> {
        let body = serde_json::to_value(update).map_err(|e| ScmError::InvalidInput { forge: GITLAB_KIND.into(), reason: e.to_string() })?;
        decode_merge_request(&self.request_text(Method::PUT, &format!("{}/merge_requests/{iid}", Self::proj(project)), Some(body)).await?)
    }
    pub async fn comment_merge_request(&self, project: &str, iid: u64, body_text: &str) -> Result<GitLabNote, ScmError> {
        decode_note(&self.request_text(Method::POST, &format!("{}/merge_requests/{iid}/notes", Self::proj(project)), Some(serde_json::json!({ "body": body_text }))).await?)
    }
    pub async fn review_merge_request(&self, project: &str, iid: u64, approve: bool, comment: Option<&str>) -> Result<(), ScmError> {
        let path = format!("{}/merge_requests/{iid}/{}", Self::proj(project), if approve { "approve" } else { "unapprove" });
        self.request_text(Method::POST, &path, None).await?;
        if let Some(text) = comment { self.comment_merge_request(project, iid, text).await?; }
        Ok(())
    }
    pub async fn merge_merge_request(&self, project: &str, req: &PullRequestMergeRequest) -> Result<PullRequestSummary, ScmError> {
        let mut body = serde_json::json!({ "squash": req.method == "squash" });
        if let Some(sha) = &req.expected_head_sha { body["sha"] = serde_json::json!(sha); }
        if let Some(msg) = &req.commit_title { body["merge_commit_message"] = serde_json::json!(msg); }
        decode_merge_request(&self.request_text(Method::PUT, &format!("{}/merge_requests/{}/merge", Self::proj(project), req.number), Some(body)).await?)
    }
    pub async fn get_mr_checks(&self, project: &str, pipeline_id: u64) -> Result<Vec<CiCheckRun>, ScmError> {
        decode_ci_checks(&self.request_text(Method::GET, &format!("{}/pipelines/{pipeline_id}/jobs?per_page={GITLAB_MAX_PER_PAGE}", Self::proj(project)), None).await?)
    }
    pub async fn get_job_log(&self, project: &str, job_id: u64) -> Result<String, ScmError> {
        self.request_text(Method::GET, &format!("{}/jobs/{job_id}/trace", Self::proj(project)), None).await
    }
    pub async fn rerun_pipeline(&self, project: &str, pipeline_id: u64) -> Result<String, ScmError> {
        self.request_text(Method::POST, &format!("{}/pipelines/{pipeline_id}/retry", Self::proj(project)), None).await
    }
    pub async fn list_issues(&self, project: &str, state: &str) -> Result<Vec<IssueSummary>, ScmError> {
        decode_issue_list(&self.request_text(Method::GET, &format!("{}/issues?state={state}&per_page={GITLAB_MAX_PER_PAGE}&with_labels_details=true", Self::proj(project)), None).await?)
    }
    pub async fn get_issue(&self, project: &str, iid: u64) -> Result<IssueSummary, ScmError> {
        decode_issue(&self.request_text(Method::GET, &format!("{}/issues/{iid}", Self::proj(project)), None).await?)
    }
    pub async fn create_issue(&self, project: &str, req: &IssueCreateRequest) -> Result<IssueSummary, ScmError> {
        let body = serde_json::json!({ "title": req.title, "description": req.body, "labels": req.labels.join(",") });
        decode_issue(&self.request_text(Method::POST, &format!("{}/issues", Self::proj(project)), Some(body)).await?)
    }
    pub async fn comment_issue(&self, project: &str, iid: u64, body_text: &str) -> Result<GitLabNote, ScmError> {
        decode_note(&self.request_text(Method::POST, &format!("{}/issues/{iid}/notes", Self::proj(project)), Some(serde_json::json!({ "body": body_text }))).await?)
    }
    pub async fn set_issue_state(&self, project: &str, iid: u64, state_event: &str) -> Result<IssueSummary, ScmError> {
        decode_issue(&self.request_text(Method::PUT, &format!("{}/issues/{iid}", Self::proj(project)), Some(serde_json::json!({ "state_event": state_event }))).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_gitlab_remotes_and_self_hosted() {
        let driver = GitLabForgeDriver;
        let r = driver.recognize_remote("git@gitlab.com:org/sub/repo.git");
        assert_eq!(r.as_ref().map(|x| x.project.as_deref()), Some(Some("org/sub/repo")));
        assert_eq!(r.as_ref().map(|x| x.owner.as_str()), Some("org/sub"));
        assert_eq!(r.as_ref().map(|x| x.repo.as_str()), Some("repo"));
        assert!(driver.recognize_remote("https://github.com/org/repo.git").is_none());
        assert!(driver.recognize_remote("https://code.internal.test/team/app.git").is_none());
        let sh = GitLabSelfHostedDriver::new(vec!["code.internal.test".into()]);
        let sr = sh.recognize_remote("ssh://git@code.internal.test:2222/team/app.git");
        assert_eq!(sr.as_ref().map(|x| x.host.as_str()), Some("code.internal.test"));
        assert_eq!(sr.as_ref().map(|x| x.web_url.as_str()), Some("https://code.internal.test/team/app"));
    }

    #[test]
    fn parses_mr_and_issue_urls_and_encodes_path() {
        let mr = parse_gitlab_mr_url("https://gitlab.com/g/s/p/-/merge_requests/42/diffs?view=inline", &[]);
        assert_eq!(mr.as_ref().map(|(_, id)| *id), Some(42));
        assert_eq!(mr.as_ref().and_then(|(r, _)| r.project.as_deref()), Some("g/s/p"));
        let legacy = parse_gitlab_mr_url("https://gitlab.example.org/team/svc/merge_requests/9", &[]);
        assert_eq!(legacy.as_ref().map(|(_, id)| *id), Some(9));
        let issue = parse_gitlab_issue_url("https://gitlab.com/g/p/-/issues/17#note_1", &[]);
        assert_eq!(issue.as_ref().map(|(_, id)| *id), Some(17));
        assert_eq!(encode_project_path("group/sub/repo"), "group%2Fsub%2Frepo");
    }

    #[test]
    fn decodes_mr_list_with_unicode_escape_and_states() -> Result<(), ScmError> {
        let payload = r#"[
          {"iid":1,"title":"Fix","description":"\u003ctag\u003e","state":"opened","work_in_progress":true,
           "source_branch":"feat","target_branch":"main","diff_refs":{"head_sha":"abc123"},
           "web_url":"https://gitlab.com/a/b/-/merge_requests/1","author":{"username":"alice"},
           "head_pipeline":{"id":99,"status":"success","source":"push"}},
          {"iid":2,"title":"Done","state":"merged","source_branch":"f2","target_branch":"main",
           "sha":"def456","web_url":"https://gitlab.com/a/b/-/merge_requests/2"}
        ]"#;
        let mrs = decode_merge_request_list(payload)?;
        assert_eq!(mrs.len(), 2);
        assert_eq!(mrs[0].state, PullRequestState::Draft);
        assert_eq!(mrs[0].body, "<tag>");
        assert_eq!(mrs[0].head_sha, "abc123");
        assert_eq!(mrs[0].author.as_deref(), Some("alice"));
        assert_eq!(mrs[0].checks[0].conclusion.as_deref(), Some("success"));
        assert_eq!(mrs[1].state, PullRequestState::Merged);
        assert_eq!(mrs[1].head_sha, "def456");
        Ok(())
    }

    #[test]
    fn decodes_issues_ci_checks_and_glab_auth() -> Result<(), ScmError> {
        let issues = decode_issue_list(r##"[
          {"iid":5,"title":"Bug","state":"opened","web_url":"https://gitlab.com/a/b/-/issues/5",
           "labels":["bug",{"name":"p1","color":"#f00"}]}
        ]"##)?;
        assert_eq!(issues[0].labels, vec!["bug".to_string(), "p1".to_string()]);
        assert_eq!(issues[0].state, IssueState::Open);
        let jobs = decode_ci_checks(r#"[{"id":7,"name":"test","status":"failed","allow_failure":false}]"#)?;
        assert!(jobs[0].required);
        assert_eq!(jobs[0].conclusion.as_deref(), Some("failed"));
        let auth = decode_glab_auth_status("gitlab.com\n  ✓ Logged in to gitlab.com as bob (cfg)");
        assert_eq!(auth, Some(("gitlab.com".into(), "bob".into())));
        Ok(())
    }

    #[test]
    fn enforces_eight_mib_cap_and_auth_headers() -> Result<(), ScmError> {
        assert_eq!(GLAB_STDOUT_MAX_BYTES, 8_000_000);
        let exact = vec![b'a'; 64];
        assert_eq!(read_bounded_bytes(&exact, 64)?.len(), 64);
        let over = vec![b'a'; 65];
        assert!(matches!(read_bounded_bytes(&over, 64), Err(ScmError::Transport { .. })));
        let mut h1 = HeaderMap::new();
        GitLabAuth::PrivateToken("glpat-test".into()).apply_headers(&mut h1)?;
        assert_eq!(h1.get("PRIVATE-TOKEN").and_then(|v| v.to_str().ok()), Some("glpat-test"));
        let mut h2 = HeaderMap::new();
        GitLabAuth::Bearer("oauth-tok".into()).apply_headers(&mut h2)?;
        assert_eq!(h2.get(AUTHORIZATION).and_then(|v| v.to_str().ok()), Some("Bearer oauth-tok"));
        Ok(())
    }

    #[tokio::test]
    async fn bounded_stream_rejects_oversized_output() {
        let data = vec![b'x'; 128];
        let err = read_stream_bounded(data.as_slice(), 64).await;
        assert!(matches!(err, Err(ScmError::Transport { .. })));
        let ok = read_stream_bounded(data.as_slice(), 128).await;
        assert_eq!(ok.as_ref().map(Vec::len), Ok(128));
    }
}
