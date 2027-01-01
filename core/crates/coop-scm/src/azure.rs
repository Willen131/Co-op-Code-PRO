use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use crate::core::{
    CiCheckRun, ForgeDriver, IssueState, IssueSummary, PullRequestState, PullRequestSummary,
    RemoteRepositoryRef, ScmError,
};

pub const AZURE_FORGE_KIND: &str = "azure-devops";
pub const AZURE_CLI_TIMEOUT: Duration = Duration::from_secs(30);
pub const AZURE_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
pub const AZURE_REST_API_VERSION: &str = "7.1";

const BUILD_POLICY_TYPE: &str = "0609b952-1397-4640-95ec-e00a01b2c241";
const STATUS_POLICY_TYPE: &str = "cbdc66da-9728-4af8-aada-9a5a32e4a226";

pub struct AzureDevOpsForgeDriver;

impl ForgeDriver for AzureDevOpsForgeDriver {
    fn kind(&self) -> &'static str { AZURE_FORGE_KIND }
    fn display_name(&self) -> &'static str { "Azure DevOps" }
    fn recognize_remote(&self, remote_url: &str) -> Option<RemoteRepositoryRef> {
        parse_azure_remote(remote_url)
    }
    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> {
        parse_azure_pr_url(url)
    }
    fn supports_issues(&self) -> bool { true }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureCliLaunch {
    pub program: PathBuf,
    pub args_prefix: Vec<String>,
    pub installer: Option<&'static str>,
}

fn percent_decode(input: &str) -> String {
    let (b, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0);
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(hi), Some(lo)) = (hex_val(b[i + 1]), hex_val(b[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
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

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn strip_qf(s: &str) -> &str { &s[..s.find(['?', '#']).unwrap_or(s.len())] }

fn split_scheme_host_path(raw: &str) -> Option<(String, String)> {
    let t = raw.trim();
    let rest = t.strip_prefix("https://").or_else(|| t.strip_prefix("http://")).or_else(|| t.strip_prefix("ssh://"))?;
    let (authority, path) = strip_qf(rest).split_once('/')?;
    let host = authority.rsplit('@').next()?.split(':').next()?.to_ascii_lowercase();
    if host.is_empty() { None } else { Some((host, path.trim_matches('/').to_string())) }
}

fn build_remote(host: &str, org: &str, project: &str, repo: &str) -> Option<RemoteRepositoryRef> {
    let (org, project, repo) = (percent_decode(org), percent_decode(project), percent_decode(repo));
    if org.is_empty() || project.is_empty() || repo.is_empty() { return None; }
    let (ep, er) = (percent_encode(&project), percent_encode(&repo));
    let web_url = if host.ends_with(".visualstudio.com") {
        format!("https://{host}/{ep}/_git/{er}")
    } else {
        format!("https://dev.azure.com/{}/{ep}/_git/{er}", percent_encode(&org))
    };
    Some(RemoteRepositoryRef {
        forge_kind: AZURE_FORGE_KIND.to_string(),
        host: host.to_string(),
        owner: org,
        repo,
        project: Some(project),
        web_url,
    })
}

fn parse_ssh_v3(host: &str, path: &str) -> Option<RemoteRepositoryRef> {
    let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    if segs.len() < 4 || segs[0] != "v3" { return None; }
    let h = if host == "vs-ssh.visualstudio.com" { format!("{}.visualstudio.com", percent_decode(segs[1])) } else { "dev.azure.com".into() };
    build_remote(&h, segs[1], segs[2], segs[3])
}

pub fn parse_azure_remote(remote_url: &str) -> Option<RemoteRepositoryRef> {
    let trimmed = strip_qf(remote_url.trim());
    if let Some(after_at) = trimmed.strip_prefix("git@").filter(|_| !trimmed.starts_with("ssh://")) {
        let (host, path) = after_at.split_once(':')?;
        let host = host.to_ascii_lowercase();
        if host == "ssh.dev.azure.com" || host == "vs-ssh.visualstudio.com" {
            return parse_ssh_v3(&host, path);
        }
    }
    let (host, path) = split_scheme_host_path(trimmed)?;
    if host == "ssh.dev.azure.com" || host == "vs-ssh.visualstudio.com" {
        return parse_ssh_v3(&host, &path);
    }
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if host == "dev.azure.com" {
        return (segs.len() >= 4 && segs[2] == "_git").then(|| build_remote(&host, segs[0], segs[1], segs[3])).flatten();
    }
    let org = host.strip_suffix(".visualstudio.com").filter(|o| !o.is_empty() && !o.contains('.'))?;
    if segs.len() >= 3 && segs[1] == "_git" {
        return build_remote(&host, org, segs[0], segs[2]);
    }
    if segs.len() >= 4 && segs[0].eq_ignore_ascii_case("DefaultCollection") && segs[2] == "_git" {
        return build_remote(&host, org, segs[1], segs[3]);
    }
    None
}

pub fn parse_azure_pr_url(url: &str) -> Option<(RemoteRepositoryRef, u64)> {
    let (repo_part, pr_part) = strip_qf(url.trim()).rsplit_once("/pullrequest/")?;
    let id = pr_part.split('/').next()?.parse::<u64>().ok().filter(|n| *n > 0)?;
    Some((parse_azure_remote(repo_part)?, id))
}

pub fn parse_azure_work_item_url(url: &str) -> Option<(String, String)> {
    let (host, path) = split_scheme_host_path(url)?;
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let idx = segs.iter().position(|s| *s == "_workitems")?;
    if segs.get(idx + 1).copied() != Some("edit") { return None; }
    let id = segs.get(idx + 2).filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))?;
    if host.ends_with(".visualstudio.com") && idx >= 1 {
        let p = if idx >= 2 && segs[0].eq_ignore_ascii_case("DefaultCollection") { 1 } else { idx - 1 };
        return Some((percent_decode(segs[p]).to_ascii_lowercase(), (*id).to_string()));
    }
    (idx >= 2).then(|| {
        (format!("{}/{}", percent_decode(segs[idx - 2]).to_ascii_lowercase(), percent_decode(segs[idx - 1]).to_ascii_lowercase()), (*id).to_string())
    })
}

pub fn canonical_repository_key(remote: &RemoteRepositoryRef) -> String {
    format!("dev.azure.com/{}/{}/_git/{}", remote.owner.to_ascii_lowercase(), remote.project.as_deref().unwrap_or("").to_ascii_lowercase(), remote.repo.to_ascii_lowercase())
}

pub fn resolve_az_launcher_from_path(is_windows: bool, launcher_path: &Path, exists: impl Fn(&Path) -> bool) -> AzureCliLaunch {
    if !is_windows {
        return AzureCliLaunch { program: PathBuf::from("az"), args_prefix: Vec::new(), installer: None };
    }
    let ext = launcher_path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    if matches!(ext.as_deref(), Some("cmd" | "bat"))
        && let Some(dir) = launcher_path.parent()
    {
        let installer = match dir.file_name().and_then(|n| n.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("wbin") => Some("MSI"),
            Some("bin") => Some("ZIP"),
            _ => None,
        };
        if let (Some(installer), Some(root)) = (installer, dir.parent()) {
            let pkg = root.join("Lib").join("site-packages").join("azure").join("cli");
            let python = root.join("python.exe");
            if exists(&pkg) && exists(&python) {
                return AzureCliLaunch { program: python, args_prefix: vec!["-IBm".into(), "azure.cli".into()], installer: Some(installer) };
            }
        }
    }
    AzureCliLaunch { program: PathBuf::from("az.cmd"), args_prefix: Vec::new(), installer: None }
}

pub fn resolve_az_launcher() -> AzureCliLaunch {
    if !cfg!(windows) {
        return AzureCliLaunch { program: PathBuf::from("az"), args_prefix: Vec::new(), installer: None };
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in ["az.cmd", "az.bat"] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return resolve_az_launcher_from_path(true, &candidate, |p| p.exists());
                }
            }
        }
    }
    AzureCliLaunch { program: PathBuf::from("az.cmd"), args_prefix: Vec::new(), installer: None }
}

fn transport_err(detail: impl Into<String>) -> ScmError {
    ScmError::Transport { forge: AZURE_FORGE_KIND.to_string(), detail: crate::transport_safe_scm_error_value(&detail.into()) }
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(mut r: R, cap: usize) -> Result<(Vec<u8>, bool), ScmError> {
    let mut buf = Vec::new();
    (&mut r).take((cap + 1) as u64).read_to_end(&mut buf).await.map_err(|e| transport_err(e.to_string()))?;
    let truncated = buf.len() > cap;
    if truncated { buf.truncate(cap); }
    Ok((buf, truncated))
}

pub async fn exec_az_json(args: &[String], cwd: Option<&Path>) -> Result<String, ScmError> {
    if args.iter().any(|arg| arg.starts_with('@')) {
        return Err(ScmError::InvalidInput { forge: AZURE_FORGE_KIND.into(), reason: "az argument must not start with '@'".into() });
    }
    let launch = resolve_az_launcher();
    let mut cmd = coop_process_guard::silent_tokio_command(&launch.program);
    cmd.args(&launch.args_prefix).args(args).kill_on_drop(true)
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    if let Some(dir) = cwd { cmd.current_dir(dir); }
    if let Some(inst) = launch.installer { cmd.env("AZ_INSTALLER", inst); }
    let mut child = cmd.spawn().map_err(|e| transport_err(format!("failed to spawn az: {e}")))?;
    let stdout = child.stdout.take().ok_or_else(|| transport_err("missing az stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| transport_err("missing az stderr"))?;
    let run = async {
        let ((out, truncated), (err, _)) = tokio::try_join!(
            read_capped(stdout, AZURE_MAX_OUTPUT_BYTES),
            read_capped(stderr, 64 * 1024)
        )?;
        let status = child.wait().await.map_err(|e| transport_err(format!("az wait failed: {e}")))?;
        if truncated { return Err(transport_err("az CLI output exceeded 8 MiB limit")); }
        if !status.success() { return Err(classify_az_error(String::from_utf8_lossy(&err).trim())); }
        String::from_utf8(out).map_err(|e| transport_err(format!("invalid UTF-8 from az: {e}")))
    };
    tokio::time::timeout(AZURE_CLI_TIMEOUT, run).await.map_err(|_| transport_err("az CLI timed out after 30s"))?
}

fn classify_az_error(stderr: &str) -> ScmError {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("not logged in") || lower.contains("az login") || lower.contains("401") {
        ScmError::AuthRequired { forge: AZURE_FORGE_KIND.into(), reason: "Run `az login` or `az devops login`.".into() }
    } else if lower.contains("429") || lower.contains("rate limit") || lower.contains("throttl") {
        ScmError::RateLimited { forge: AZURE_FORGE_KIND.into(), retry_after_ms: None }
    } else if lower.contains("404") || lower.contains("does not exist") || lower.contains("not found") {
        ScmError::NotFound { forge: AZURE_FORGE_KIND.into(), resource: crate::transport_safe_scm_error_value(stderr) }
    } else {
        transport_err(stderr)
    }
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for key in path { cur = cur.get(*key)?; }
    cur.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn pr_from_value(v: &Value) -> Option<PullRequestSummary> {
    let number = v.get("pullRequestId")?.as_u64()?;
    let title = v.get("title")?.as_str()?.to_string();
    let head = v.get("sourceRefName")?.as_str()?.trim();
    let base = v.get("targetRefName")?.as_str()?.trim();
    let is_draft = v.get("isDraft").and_then(Value::as_bool).unwrap_or(false);
    let state = match str_at(v, &["status"]).map(str::to_ascii_lowercase).as_deref() {
        Some("completed") => PullRequestState::Merged,
        Some("abandoned") => PullRequestState::Closed,
        _ if is_draft => PullRequestState::Draft,
        _ => PullRequestState::Open,
    };
    let web_url = str_at(v, &["_links", "web", "href"]).map(str::to_string)
        .or_else(|| str_at(v, &["repository", "webUrl"]).map(|w| format!("{}/pullrequest/{number}", w.trim_end_matches('/'))))
        .or_else(|| {
            let (api, _) = str_at(v, &["url"])?.split_once("/_apis/")?;
            let proj = str_at(v, &["repository", "project", "name"])?;
            let repo = str_at(v, &["repository", "name"])?;
            Some(format!("{api}/{}/_git/{}/pullrequest/{number}", percent_encode(proj), percent_encode(repo)))
        }).unwrap_or_default();
    let author = str_at(v, &["createdBy", "uniqueName"]).or_else(|| str_at(v, &["createdBy", "displayName"])).map(str::to_string);
    Some(PullRequestSummary {
        forge_kind: AZURE_FORGE_KIND.into(),
        number,
        title,
        body: v.get("description").and_then(Value::as_str).unwrap_or_default().to_string(),
        state,
        head_branch: head.strip_prefix("refs/heads/").unwrap_or(head).to_string(),
        base_branch: base.strip_prefix("refs/heads/").unwrap_or(base).to_string(),
        head_sha: str_at(v, &["lastMergeSourceCommit", "commitId"]).unwrap_or_default().to_string(),
        web_url,
        author,
        checks: Vec::new(),
    })
}

pub fn parse_pr_json(raw: &str) -> Result<PullRequestSummary, ScmError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| transport_err(format!("invalid Azure PR JSON: {e}")))?;
    pr_from_value(&v).ok_or_else(|| transport_err("missing required fields in Azure PR JSON"))
}

pub fn parse_pr_list_json(raw: &str) -> Result<Vec<PullRequestSummary>, ScmError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| transport_err(format!("invalid Azure PR list JSON: {e}")))?;
    let arr = v.as_array().or_else(|| v.get("value").and_then(Value::as_array)).ok_or_else(|| transport_err("expected PR JSON array or value page"))?;
    Ok(arr.iter().filter_map(pr_from_value).collect())
}

pub fn parse_policy_checks_json(raw: &str, is_draft: bool) -> Result<Vec<CiCheckRun>, ScmError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| transport_err(format!("invalid policy JSON: {e}")))?;
    let arr = v.as_array().ok_or_else(|| transport_err("expected JSON array for policies"))?;
    let mut checks = Vec::new();
    for entry in arr {
        let cfg = entry.get("configuration");
        let type_id = cfg.and_then(|c| str_at(c, &["type", "id"])).unwrap_or("").to_ascii_lowercase();
        if (type_id != BUILD_POLICY_TYPE && type_id != STATUS_POLICY_TYPE)
            || cfg.and_then(|c| c.get("isEnabled").and_then(Value::as_bool)) == Some(false)
            || cfg.and_then(|c| c.get("isDeleted").and_then(Value::as_bool)) == Some(true)
        { continue; }
        let status_raw = str_at(entry, &["status"]).unwrap_or("").to_ascii_lowercase();
        let build_id = entry.get("context").and_then(|c| c.get("buildId")).and_then(Value::as_i64);
        if is_draft && status_raw == "queued" && build_id.is_none() { continue; }
        let required = cfg.and_then(|c| c.get("isBlocking").and_then(Value::as_bool)).unwrap_or(false);
        let expired = entry.get("context").and_then(|c| c.get("isExpired").and_then(Value::as_bool)).unwrap_or(false);
        let manual = cfg.and_then(|c| c.get("settings")?.get("manualQueueOnly")?.as_bool()).unwrap_or(false);
        let (status, conclusion) = match status_raw.as_str() {
            "approved" => ("completed", Some("success")),
            "rejected" | "broken" => ("completed", Some("failure")),
            "notapplicable" => ("completed", Some("skipped")),
            "queued" if expired || manual => if required { ("queued", Some("action_required")) } else { ("completed", Some("skipped")) },
            _ => ("pending", None),
        };
        let name = cfg.and_then(|c| {
            str_at(c, &["settings", "displayName"]).or_else(|| str_at(c, &["settings", "defaultDisplayName"]))
                .or_else(|| str_at(entry, &["context", "buildDefinitionName"]))
                .or_else(|| str_at(c, &["settings", "statusName"])).or_else(|| str_at(c, &["type", "displayName"]))
        }).unwrap_or("Policy").to_string();
        let details_url = build_id.and_then(|bid| {
            let (proj_url, _) = cfg.and_then(|c| str_at(c, &["url"]))?.split_once("/_apis/")?;
            Some(format!("{proj_url}/_build/results?buildId={bid}"))
        });
        let id = str_at(entry, &["evaluationId"]).map(str::to_string).or_else(|| build_id.map(|b| b.to_string())).unwrap_or_else(|| name.clone());
        checks.push(CiCheckRun { id, name, status: status.into(), conclusion: conclusion.map(str::to_string), details_url, required });
    }
    Ok(checks)
}

fn work_item_web_url(api_url: Option<&str>, project: Option<&str>, id: u64) -> String {
    let (Some(url), Some(project)) = (api_url, project) else { return String::new(); };
    let lower = url.to_ascii_lowercase();
    let Some(idx) = lower.find("/_apis/wit/workitems/") else { return String::new(); };
    let prefix = &url[..idx];
    let Some((host, path)) = split_scheme_host_path(&format!("{prefix}/")) else { return String::new(); };
    let scheme = if lower.starts_with("http://") { "http" } else { "https" };
    if host.ends_with(".visualstudio.com") {
        format!("{scheme}://{host}/{}/_workitems/edit/{id}", percent_encode(project))
    } else if let Some(org) = path.split('/').find(|s| !s.is_empty()) {
        format!("{scheme}://{host}/{org}/{}/_workitems/edit/{id}", percent_encode(project))
    } else { String::new() }
}

fn work_item_from_value(v: &Value) -> Option<IssueSummary> {
    let id = v.get("id")?.as_u64().filter(|n| *n > 0)?;
    let fields = v.get("fields")?;
    let title = str_at(fields, &["System.Title"])?.to_string();
    let state = match str_at(fields, &["System.State"]).map(str::to_ascii_lowercase).as_deref() {
        Some("closed" | "done" | "removed" | "resolved" | "completed") => IssueState::Closed,
        Some("active" | "doing" | "in progress") => IssueState::InProgress,
        _ => IssueState::Open,
    };
    let mut seen = HashSet::new();
    let labels: Vec<String> = fields.get("System.Tags").and_then(Value::as_str).unwrap_or("")
        .split(';').map(str::trim).filter(|t| !t.is_empty() && seen.insert(t.to_string())).map(str::to_string).collect();
    let project = str_at(fields, &["System.TeamProject"]);
    Some(IssueSummary {
        tracker_kind: AZURE_FORGE_KIND.into(),
        identifier: format!("#{id}"),
        title,
        body: fields.get("System.Description").and_then(Value::as_str).unwrap_or_default().to_string(),
        state,
        web_url: work_item_web_url(str_at(v, &["url"]), project, id),
        labels,
    })
}

pub fn parse_work_item_json(raw: &str) -> Result<IssueSummary, ScmError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| transport_err(format!("invalid work item JSON: {e}")))?;
    work_item_from_value(&v).ok_or_else(|| transport_err("missing required fields in Azure work item JSON"))
}

pub fn parse_work_item_list_json(raw: &str) -> Result<Vec<IssueSummary>, ScmError> {
    let v: Value = serde_json::from_str(raw).map_err(|e| transport_err(format!("invalid work item list JSON: {e}")))?;
    let arr = v.as_array().or_else(|| v.get("value").and_then(Value::as_array)).ok_or_else(|| transport_err("expected work item array or value page"))?;
    Ok(arr.iter().filter_map(work_item_from_value).collect())
}

pub fn azure_pat_auth_header(pat: &str) -> Result<String, ScmError> {
    if pat.is_empty() || !pat.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(ScmError::AuthRequired { forge: AZURE_FORGE_KIND.into(), reason: "PAT is empty or contains invalid header characters.".into() });
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!(":{pat}"));
    Ok(format!("Basic {encoded}"))
}

pub struct AzureRestClient { client: crate::http::ForgeHttp, auth_header: String }

impl AzureRestClient {
    pub fn new(pat: &str) -> Result<Self, ScmError> {
        let auth_header = azure_pat_auth_header(pat)?;
        let client = crate::http::ForgeHttp::new(AZURE_FORGE_KIND, AZURE_CLI_TIMEOUT)?;
        Ok(Self { client, auth_header })
    }
    async fn get_capped(&self, url: &str) -> Result<String, ScmError> {
        let mut resp = self.client.request(reqwest::Method::GET, url).header(reqwest::header::AUTHORIZATION, &self.auth_header)
            .header(reqwest::header::ACCEPT, "application/json").send().await.map_err(|e| transport_err(e.to_string()))?;
        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return Err(ScmError::AuthRequired { forge: AZURE_FORGE_KIND.into(), reason: format!("Azure DevOps REST HTTP {status}") });
        }
        if status == 404 { return Err(ScmError::NotFound { forge: AZURE_FORGE_KIND.into(), resource: crate::transport_safe_scm_error_value(url) }); }
        if status == 429 { return Err(ScmError::RateLimited { forge: AZURE_FORGE_KIND.into(), retry_after_ms: None }); }
        if !(200..300).contains(&status) { return Err(transport_err(format!("Azure DevOps REST HTTP {status}"))); }
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| transport_err(e.to_string()))? {
            if buf.len().saturating_add(chunk.len()) > AZURE_MAX_OUTPUT_BYTES {
                return Err(transport_err("Azure DevOps REST response exceeded 8 MiB limit"));
            }
            buf.extend_from_slice(&chunk);
        }
        String::from_utf8(buf).map_err(|e| transport_err(e.to_string()))
    }
    fn api_base(repo: &RemoteRepositoryRef) -> Result<String, ScmError> {
        let project = repo.project.as_deref().ok_or_else(|| ScmError::InvalidInput { forge: AZURE_FORGE_KIND.into(), reason: "missing Azure project".into() })?;
        Ok(if repo.host.ends_with(".visualstudio.com") {
            format!("https://{}/{}/_apis", repo.host, percent_encode(project))
        } else {
            format!("https://{}/{}/{}/_apis", repo.host, percent_encode(&repo.owner), percent_encode(project))
        })
    }
    pub async fn get_pull_request(&self, repo: &RemoteRepositoryRef, id: u64) -> Result<PullRequestSummary, ScmError> {
        let url = format!("{}/git/repositories/{}/pullrequests/{id}?api-version={AZURE_REST_API_VERSION}", Self::api_base(repo)?, percent_encode(&repo.repo));
        parse_pr_json(&self.get_capped(&url).await?)
    }
    pub async fn list_pull_requests(&self, repo: &RemoteRepositoryRef, status: Option<&str>) -> Result<Vec<PullRequestSummary>, ScmError> {
        let st = status.unwrap_or("active");
        let url = format!("{}/git/repositories/{}/pullrequests?searchCriteria.status={st}&api-version={AZURE_REST_API_VERSION}", Self::api_base(repo)?, percent_encode(&repo.repo));
        parse_pr_list_json(&self.get_capped(&url).await?)
    }
    pub async fn get_work_item(&self, repo: &RemoteRepositoryRef, id: u64) -> Result<IssueSummary, ScmError> {
        let url = format!("{}/wit/workitems/{id}?api-version={AZURE_REST_API_VERSION}", Self::api_base(repo)?);
        parse_work_item_json(&self.get_capped(&url).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn recognizes_modern_and_legacy_https_and_ssh_remotes() -> TestResult {
        let driver = AzureDevOpsForgeDriver;
        assert_eq!(driver.kind(), "azure-devops");
        assert!(driver.supports_issues());

        let modern = driver.recognize_remote("https://dev.azure.com/acme/Web%20App/_git/frontend")
            .ok_or("missing modern https remote")?;
        assert_eq!(modern.host, "dev.azure.com");
        assert_eq!(modern.owner, "acme");
        assert_eq!(modern.project.as_deref(), Some("Web App"));
        assert_eq!(modern.repo, "frontend");

        let legacy = driver.recognize_remote("https://acme.visualstudio.com/DefaultCollection/core/_git/api")
            .ok_or("missing legacy https remote")?;
        assert_eq!(legacy.host, "acme.visualstudio.com");
        assert_eq!(legacy.owner, "acme");
        assert_eq!(legacy.project.as_deref(), Some("core"));
        assert_eq!(legacy.repo, "api");

        let ssh_modern = driver.recognize_remote("git@ssh.dev.azure.com:v3/acme/core/api")
            .ok_or("missing modern ssh remote")?;
        assert_eq!(canonical_repository_key(&ssh_modern), canonical_repository_key(&legacy));

        let ssh_legacy = driver.recognize_remote("git@vs-ssh.visualstudio.com:v3/acme/core/api")
            .ok_or("missing legacy ssh remote")?;
        assert_eq!(ssh_legacy.host, "acme.visualstudio.com");
        assert!(driver.recognize_remote("https://github.com/acme/api").is_none());
        Ok(())
    }

    #[test]
    fn parses_pr_and_work_item_urls() -> TestResult {
        let driver = AzureDevOpsForgeDriver;
        let (r1, id1) = driver.parse_change_request_url("https://dev.azure.com/acme/proj/_git/repo/pullrequest/42?a=1")
            .ok_or("failed modern pr url")?;
        assert_eq!((r1.repo.as_str(), id1), ("repo", 42));
        let (r2, id2) = driver.parse_change_request_url("https://acme.visualstudio.com/proj/_git/repo/pullrequest/7")
            .ok_or("failed legacy pr url")?;
        assert_eq!((r2.owner.as_str(), id2), ("acme", 7));
        assert_eq!(parse_azure_work_item_url("https://dev.azure.com/Acme/Web%20App/_workitems/edit/99"), Some(("acme/web app".into(), "99".into())));
        assert_eq!(parse_azure_work_item_url("https://acme.visualstudio.com/core/_workitems/edit/12"), Some(("core".into(), "12".into())));
        Ok(())
    }

    #[test]
    fn resolves_az_launcher_cross_platform() {
        let posix = resolve_az_launcher_from_path(false, Path::new("/usr/bin/az"), |_| true);
        assert_eq!(posix.program, PathBuf::from("az"));
        assert!(posix.installer.is_none());

        let msi = resolve_az_launcher_from_path(true, Path::new("C:/AzureCLI/wbin/az.cmd"), |_| true);
        assert_eq!(msi.installer, Some("MSI"));
        assert_eq!(msi.args_prefix, vec!["-IBm", "azure.cli"]);

        let zip = resolve_az_launcher_from_path(true, Path::new("C:/az/bin/az.bat"), |_| true);
        assert_eq!(zip.installer, Some("ZIP"));

        let decoy = resolve_az_launcher_from_path(true, Path::new("C:/tool/bin/az.cmd"), |_| false);
        assert_eq!(decoy.program, PathBuf::from("az.cmd"));
        assert!(decoy.installer.is_none());
    }

    #[test]
    fn parses_pr_policy_and_work_item_json() -> TestResult {
        let pr = parse_pr_json(r#"{
            "pullRequestId": 15, "title": "Fix bug", "description": "desc",
            "status": "active", "isDraft": true,
            "sourceRefName": "refs/heads/feat/x", "targetRefName": "refs/heads/main",
            "lastMergeSourceCommit": { "commitId": "abc123" },
            "createdBy": { "uniqueName": "dev@acme.com" },
            "repository": { "webUrl": "https://dev.azure.com/acme/p/_git/r" }
        }"#)?;
        assert_eq!((pr.number, pr.state), (15, PullRequestState::Draft));
        assert_eq!((pr.head_branch.as_str(), pr.base_branch.as_str()), ("feat/x", "main"));
        assert_eq!(pr.web_url, "https://dev.azure.com/acme/p/_git/r/pullrequest/15");

        let list = parse_pr_list_json(r#"{"value":[{"pullRequestId":2,"title":"Done","status":"completed","sourceRefName":"refs/heads/a","targetRefName":"refs/heads/b"}]}"#)?;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].state, PullRequestState::Merged);

        let checks = parse_policy_checks_json(r#"[
            {"evaluationId":"e1","status":"queued","context":{"isExpired":true,"buildId":9},"configuration":{"isBlocking":true,"url":"https://dev.azure.com/acme/p/_apis/policy/1","type":{"id":"0609b952-1397-4640-95ec-e00a01b2c241"},"settings":{"displayName":"CI"}}},
            {"evaluationId":"e2","status":"approved","configuration":{"isBlocking":false,"type":{"id":"cbdc66da-9728-4af8-aada-9a5a32e4a226"},"settings":{"statusName":"lint"}}},
            {"evaluationId":"e3","status":"approved","configuration":{"isBlocking":true,"type":{"id":"fa4e907d-c16b-4a4c-9dfa-4906e5d171dd"}}}
        ]"#, false)?;
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0].conclusion.as_deref(), Some("action_required"));
        assert_eq!(checks[0].details_url.as_deref(), Some("https://dev.azure.com/acme/p/_build/results?buildId=9"));
        assert_eq!(checks[1].conclusion.as_deref(), Some("success"));

        let wi = parse_work_item_json(r#"{
            "id": 77, "url": "https://acme.visualstudio.com/_apis/wit/workItems/77",
            "fields": { "System.Title": "Ship it", "System.State": "Resolved", "System.TeamProject": "Core", "System.Tags": "bug; p1; bug", "System.Description": "details" }
        }"#)?;
        assert_eq!((wi.identifier.as_str(), wi.state), ("#77", IssueState::Closed));
        assert_eq!(wi.labels, vec!["bug", "p1"]);
        assert_eq!(wi.web_url, "https://acme.visualstudio.com/Core/_workitems/edit/77");
        Ok(())
    }

    #[test]
    fn constructs_and_validates_pat_basic_auth_header() -> TestResult {
        let header = azure_pat_auth_header("secret-pat")?;
        assert_eq!(header, "Basic OnNlY3JldC1wYXQ=");
        assert!(azure_pat_auth_header("").is_err());
        assert!(azure_pat_auth_header("bad\npat").is_err());
        Ok(())
    }
}
