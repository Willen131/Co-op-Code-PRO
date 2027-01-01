use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use regex::Regex;
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncReadExt;

use crate::core::{
    CiCheckRun, ForgeDriver, IssueState, IssueSummary, PullRequestState, PullRequestSummary,
    RemoteRepositoryRef, ScmCredential, ScmError,
};
use coop_process_guard::{GuardedChild, SpawnSpec};

pub const FORGEJO_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
pub const FORGEJO_DEFAULT_HOSTS: &[&str] = &["codeberg.org", "forgejo.org", "gitea.com"];

const FORGE_KIND: &str = "forgejo";
const DEFAULT_TIMEOUT_SECS: u64 = 30;

pub struct ForgejoForgeDriver;

impl ForgeDriver for ForgejoForgeDriver {
    fn kind(&self) -> &'static str { FORGE_KIND }
    fn display_name(&self) -> &'static str { "Forgejo" }
    fn recognize_remote(&self, remote_url: &str) -> Option<RemoteRepositoryRef> {
        let parsed = parse_forgejo_remote(remote_url)?;
        is_known_forgejo_host(&parsed.host).then_some(parsed)
    }
    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> {
        parse_forgejo_change_request_url(url, &[])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgejoLoginEntry {
    pub name: String,
    pub url: String,
    pub ssh_host: Option<String>,
    pub valid: Option<String>,
    pub user: String,
    pub default: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForgejoKeyType { Application, OAuth }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgejoHostKey {
    #[serde(rename = "type")]
    pub key_type: ForgejoKeyType,
    pub token: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgejoKeysConfig {
    #[serde(default)]
    pub hosts: BTreeMap<String, ForgejoHostKey>,
    #[serde(default)]
    pub aliases: BTreeMap<String, String>,
}

pub fn parse_forgejo_logins(raw: &str) -> Vec<ForgejoLoginEntry> {
    serde_json::from_str(raw).unwrap_or_default()
}

pub fn parse_forgejo_keys(raw: &str) -> Result<ForgejoKeysConfig, ScmError> {
    serde_json::from_str(raw).map_err(|err| ScmError::InvalidInput {
        forge: FORGE_KIND.to_string(),
        reason: format!("invalid forgejo-cli keys.json: {err}"),
    })
}

pub fn forgejo_keys_paths(platform: &str, home: &str, data_home: Option<&str>, app_data: Option<&str>) -> Vec<PathBuf> {
    match platform {
        "macos" | "darwin" => ["forgejo-cli", "Cyborus"].into_iter().map(|org| {
            Path::new(home).join("Library").join("Application Support").join(format!("{org}.forgejo-cli")).join("keys.json")
        }).collect(),
        "windows" | "win32" => {
            let base = app_data.filter(|v| !v.is_empty()).map(PathBuf::from)
                .unwrap_or_else(|| Path::new(home).join("AppData").join("Roaming"));
            ["forgejo-cli", "Cyborus"].into_iter().map(|org| {
                base.join(org).join("forgejo-cli").join("data").join("keys.json")
            }).collect()
        }
        _ => {
            let base = data_home.filter(|v| !v.is_empty() && Path::new(v).is_absolute()).map(PathBuf::from)
                .unwrap_or_else(|| Path::new(home).join(".local").join("share"));
            vec![base.join("forgejo-cli").join("keys.json")]
        }
    }
}

pub fn resolve_forgejo_credential(
    host: &str,
    settings_token: Option<&str>,
    keys: Option<&ForgejoKeysConfig>,
    tea_logins: &[ForgejoLoginEntry],
    env_token: Option<&str>,
) -> Option<ScmCredential> {
    let norm_host = host.trim().to_ascii_lowercase();
    let tea_user = tea_logins
        .iter()
        .find(|entry| url_host_lower(&entry.url).as_deref() == Some(norm_host.as_str()))
        .map(|entry| entry.user.clone());

    if let Some(tok) = settings_token.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(ScmCredential {
            host: norm_host,
            token: tok.to_string(),
            username: tea_user,
            source: "settings".to_string(),
        });
    }
    if let Some(cfg) = keys {
        let key_host = cfg
            .aliases
            .iter()
            .find(|(alias, _)| alias.eq_ignore_ascii_case(&norm_host))
            .map(|(_, target)| target.to_ascii_lowercase())
            .unwrap_or_else(|| norm_host.clone());
        if let Some((_, entry)) = cfg
            .hosts
            .iter()
            .find(|(h, _)| h.eq_ignore_ascii_case(&key_host) || h.eq_ignore_ascii_case(&norm_host))
            && !entry.token.trim().is_empty()
        {
            return Some(ScmCredential {
                host: norm_host,
                token: entry.token.clone(),
                username: tea_user,
                source: "forgejo-cli".to_string(),
            });
        }
    }
    if let Some(tok) = env_token.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(ScmCredential {
            host: norm_host,
            token: tok.to_string(),
            username: tea_user,
            source: "env".to_string(),
        });
    }
    None
}

fn is_known_forgejo_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let bare = h.split(':').next().unwrap_or(h.as_str());
    FORGEJO_DEFAULT_HOSTS.contains(&bare)
}

fn url_host_lower(raw: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(raw).ok()?;
    Some(parsed.host_str()?.to_ascii_lowercase())
}

pub fn parse_forgejo_remote(value: &str) -> Option<RemoteRepositoryRef> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (host, path) = if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("ssh://")
    {
        let parsed = reqwest::Url::parse(trimmed).ok()?;
        let host_str = parsed.host_str()?.to_ascii_lowercase();
        let host = match parsed.port() {
            Some(p) => format!("{host_str}:{p}"),
            None => host_str,
        };
        let path = parsed
            .path()
            .trim_matches('/')
            .trim_end_matches(".git")
            .to_string();
        (host, path)
    } else {
        let re = Regex::new(r"^(?:[^@/]+@)?([^:/]+):([^/].*)$").ok()?;
        let caps = re.captures(trimmed)?;
        let host = caps.get(1)?.as_str().to_ascii_lowercase();
        let path = caps
            .get(2)?
            .as_str()
            .trim_matches('/')
            .trim_end_matches(".git")
            .to_string();
        (host, path)
    };
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.to_string();
    if parts.next().is_some() {
        return None;
    }
    let web_url = format!("https://{host}/{owner}/{repo}");
    Some(RemoteRepositoryRef {
        forge_kind: FORGE_KIND.to_string(),
        host,
        owner,
        repo,
        project: None,
        web_url,
    })
}

pub fn parse_forgejo_change_request_url(
    url: &str,
    extra_hosts: &[String],
) -> Option<(RemoteRepositoryRef, u64)> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return None;
    }
    let host_str = parsed.host_str()?.to_ascii_lowercase();
    let host = match parsed.port() {
        Some(p) => format!("{host_str}:{p}"),
        None => host_str.clone(),
    };
    let allowed = is_known_forgejo_host(&host)
        || extra_hosts
            .iter()
            .any(|h| h.eq_ignore_ascii_case(&host) || h.eq_ignore_ascii_case(&host_str));
    if !allowed {
        return None;
    }
    let segments: Vec<&str> = parsed.path().split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() < 4 || (segments[2] != "pulls" && segments[2] != "pull") {
        return None;
    }
    let number = segments[3].parse::<u64>().ok()?;
    if number == 0 {
        return None;
    }
    let owner = segments[0].to_string();
    let repo = segments[1].trim_end_matches(".git").to_string();
    let web_url = format!("{}://{host}/{owner}/{repo}", parsed.scheme());
    Some((
        RemoteRepositoryRef {
            forge_kind: FORGE_KIND.to_string(),
            host,
            owner,
            repo,
            project: None,
            web_url,
        },
        number,
    ))
}

pub fn matches_context_glob(glob: &str, name: &str) -> bool {
    let pattern: Vec<char> = glob.chars().collect();
    let text: Vec<char> = name.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut resume = 0usize;
    while t < text.len() {
        if pattern.get(p) == Some(&'*') {
            star = Some(p);
            p += 1;
            resume = t;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some(s) = star {
            p = s + 1;
            resume += 1;
            t = resume;
        } else {
            return false;
        }
    }
    while pattern.get(p) == Some(&'*') {
        p += 1;
    }
    p == pattern.len()
}

pub fn mark_required_checks(checks: &[CiCheckRun], enable_status_check: bool, status_check_contexts: &[String]) -> Vec<CiCheckRun> {
    if !enable_status_check || status_check_contexts.is_empty() { return checks.to_vec(); }
    let mut seen_unsupported = HashSet::new();
    let unsupported: Vec<String> = status_check_contexts.iter()
        .filter(|c| c.contains('[') || c.contains(']') || c.contains('{') || c.contains('}') || c.contains('\\'))
        .filter(|c| seen_unsupported.insert((*c).clone())).cloned().collect();
    if !unsupported.is_empty() {
        let mut out = checks.to_vec();
        for name in unsupported {
            out.push(CiCheckRun { id: format!("unsupported:{name}"), name, status: "pending".into(), conclusion: None, details_url: None, required: true });
        }
        return out;
    }
    let mut seen = HashSet::new();
    let patterns: Vec<String> = status_check_contexts.iter().filter(|c| seen.insert((*c).clone())).cloned().collect();
    let mut out: Vec<CiCheckRun> = checks.iter().map(|c| {
        let mut next = c.clone();
        if patterns.iter().any(|p| matches_context_glob(p, &c.name)) { next.required = true; }
        next
    }).collect();
    for name in patterns {
        if !name.trim().is_empty() && !checks.iter().any(|c| matches_context_glob(&name, &c.name)) {
            out.push(CiCheckRun { id: format!("missing:{name}"), name, status: "pending".into(), conclusion: None, details_url: None, required: true });
        }
    }
    out
}

pub struct ForgejoClient {
    base_url: String,
    token: Option<String>,
    http: crate::http::ForgeHttp,
    max_output_bytes: usize,
}

impl ForgejoClient {
    pub fn new(base_url: impl Into<String>, token: Option<String>) -> Result<Self, ScmError> {
        let http = crate::http::ForgeHttp::new(FORGE_KIND, Duration::from_secs(DEFAULT_TIMEOUT_SECS))?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            token,
            http,
            max_output_bytes: FORGEJO_MAX_OUTPUT_BYTES,
        })
    }

    pub fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes.max(1);
        self
    }

    pub fn api_url(&self, path: &str) -> Result<String, ScmError> {
        if path.contains("..") {
            return Err(ScmError::InvalidInput {
                forge: FORGE_KIND.to_string(),
                reason: "API path must not contain '..'".to_string(),
            });
        }
        let clean = path.trim_start_matches('/');
        let url = format!("{}/api/v1/{clean}", self.base_url);
        reqwest::Url::parse(&url).map_err(|err| ScmError::InvalidInput {
            forge: FORGE_KIND.to_string(),
            reason: format!("invalid Forgejo API URL: {err}"),
        })?;
        Ok(url)
    }

    pub fn map_http_status(status: StatusCode, retry_after: Option<&str>, body: &str) -> ScmError {
        match status {
            StatusCode::TOO_MANY_REQUESTS => ScmError::RateLimited {
                forge: FORGE_KIND.to_string(),
                retry_after_ms: retry_after
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(|secs| secs.saturating_mul(1000)),
            },
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ScmError::AuthRequired {
                forge: FORGE_KIND.to_string(),
                reason: format!("HTTP {}: {}", status.as_u16(), truncate_detail(body)),
            },
            StatusCode::NOT_FOUND => ScmError::NotFound {
                forge: FORGE_KIND.to_string(),
                resource: truncate_detail(body),
            },
            _ => ScmError::Transport {
                forge: FORGE_KIND.to_string(),
                detail: format!("HTTP {}: {}", status.as_u16(), truncate_detail(body)),
            },
        }
    }

    pub async fn fetch_json(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ScmError> {
        let url = self.api_url(path)?;
        let mut req = self.http.request(method, &url).header("Accept", "application/json");
        if let Some(tok) = self.token.as_deref().filter(|t| !t.trim().is_empty()) {
            req = req.header("Authorization", format!("token {tok}"));
        }
        if let Some(payload) = body {
            req = req.json(payload);
        }
        let mut resp = req.send().await.map_err(|err| ScmError::Transport {
            forge: FORGE_KIND.to_string(),
            detail: crate::transport_safe_scm_error_value(&err.to_string()),
        })?;
        let status = resp.status();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|err| ScmError::Transport {
            forge: FORGE_KIND.to_string(),
            detail: crate::transport_safe_scm_error_value(&err.to_string()),
        })? {
            if buf.len().saturating_add(chunk.len()) > self.max_output_bytes {
                return Err(ScmError::Transport {
                    forge: FORGE_KIND.to_string(),
                    detail: format!("response exceeded {} byte cap", self.max_output_bytes),
                });
            }
            buf.extend_from_slice(&chunk);
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        if !status.is_success() {
            return Err(Self::map_http_status(status, retry_after.as_deref(), &text));
        }
        serde_json::from_str::<Value>(&text).map_err(|err| ScmError::Transport {
            forge: FORGE_KIND.to_string(),
            detail: format!("invalid Forgejo JSON response: {err}"),
        })
    }
}

pub async fn run_forgejo_cli(
    command: &str,
    args: &[String],
    cwd: &Path,
    max_output_bytes: usize,
) -> Result<String, ScmError> {
    if command != "fj" && command != "tea" {
        return Err(ScmError::InvalidInput {
            forge: FORGE_KIND.to_string(),
            reason: format!("unsupported Forgejo CLI command: {command}"),
        });
    }
    let cap = max_output_bytes.clamp(1, FORGEJO_MAX_OUTPUT_BYTES);
    let mut child = GuardedChild::spawn(SpawnSpec {
        program: PathBuf::from(command),
        args: args.iter().map(Into::into).collect(),
        cwd: Some(cwd.to_path_buf()),
        env_clear: false,
        envs: Vec::new(),
        kill_on_parent_death: true,
        hide_window: true,
        extra_pipes: 0,
    })
    .map_err(|err| ScmError::Transport {
        forge: FORGE_KIND.to_string(),
        detail: format!("failed to spawn {command}: {err}"),
    })?;
    let mut stdout_buf = Vec::new();
    if let Some(stdout) = child.take_stdout() {
        let mut reader = stdout.take((cap as u64).saturating_add(1));
        reader
            .read_to_end(&mut stdout_buf)
            .await
            .map_err(|err| ScmError::Transport {
                forge: FORGE_KIND.to_string(),
                detail: crate::transport_safe_scm_error_value(&err.to_string()),
            })?;
    }
    let status = tokio::time::timeout(Duration::from_secs(DEFAULT_TIMEOUT_SECS), child.wait())
        .await
        .map_err(|_| ScmError::Transport {
            forge: FORGE_KIND.to_string(),
            detail: format!("{command} timed out after {DEFAULT_TIMEOUT_SECS}s"),
        })?
        .map_err(|err| ScmError::Transport {
            forge: FORGE_KIND.to_string(),
            detail: crate::transport_safe_scm_error_value(&err.to_string()),
        })?;
    if stdout_buf.len() > cap {
        return Err(ScmError::Transport {
            forge: FORGE_KIND.to_string(),
            detail: format!("{command} output exceeded {cap} byte cap"),
        });
    }
    if !status.success() {
        return Err(ScmError::Transport {
            forge: FORGE_KIND.to_string(),
            detail: format!("{command} exited with status {status}"),
        });
    }
    Ok(String::from_utf8_lossy(&stdout_buf).into_owned())
}

pub fn parse_pull_request_json(value: &Value) -> Result<PullRequestSummary, ScmError> {
    let number = value.get("number").and_then(Value::as_u64).ok_or_else(|| {
        ScmError::InvalidInput { forge: FORGE_KIND.into(), reason: "missing PR number".into() }
    })?;
    let merged = value.get("merged").and_then(Value::as_bool).unwrap_or(false);
    let draft = value.get("draft").and_then(Value::as_bool).unwrap_or(false);
    let raw_state = value.get("state").and_then(Value::as_str).unwrap_or("open");
    let state = if merged { PullRequestState::Merged }
        else if raw_state.eq_ignore_ascii_case("closed") { PullRequestState::Closed }
        else if draft { PullRequestState::Draft }
        else { PullRequestState::Open };
    Ok(PullRequestSummary {
        forge_kind: FORGE_KIND.into(),
        number,
        title: str_field(value, "title"),
        body: str_field(value, "body"),
        state,
        head_branch: ptr_str(value, "/head/ref"),
        base_branch: ptr_str(value, "/base/ref"),
        head_sha: ptr_str(value, "/head/sha"),
        web_url: str_field(value, "html_url"),
        author: value.pointer("/user/login").and_then(Value::as_str).map(ToOwned::to_owned),
        checks: Vec::new(),
    })
}

pub fn parse_issue_json(value: &Value) -> Result<IssueSummary, ScmError> {
    let number = value.get("number").and_then(Value::as_u64).ok_or_else(|| {
        ScmError::InvalidInput { forge: FORGE_KIND.into(), reason: "missing issue number".into() }
    })?;
    let state = if value.get("state").and_then(Value::as_str).is_some_and(|s| s.eq_ignore_ascii_case("closed")) {
        IssueState::Closed
    } else { IssueState::Open };
    let labels = value.get("labels").and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(|l| l.get("name").and_then(Value::as_str).map(ToOwned::to_owned)).collect())
        .unwrap_or_default();
    Ok(IssueSummary {
        tracker_kind: FORGE_KIND.into(),
        identifier: format!("#{number}"),
        title: str_field(value, "title"),
        body: str_field(value, "body"),
        state,
        web_url: str_field(value, "html_url"),
        labels,
    })
}

fn ptr_str(value: &Value, ptr: &str) -> String {
    value.pointer(ptr).and_then(Value::as_str).unwrap_or_default().into()
}
fn str_field(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().into()
}
fn truncate_detail(raw: &str) -> String { crate::transport_safe_scm_error_value(raw).chars().take(240).collect() }

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_remotes_and_pr_urls() {
        let driver = ForgejoForgeDriver;
        let r = driver.recognize_remote("git@codeberg.org:alice/demo.git");
        assert_eq!(r.as_ref().map(|x| (x.host.as_str(), x.owner.as_str(), x.repo.as_str())),
            Some(("codeberg.org", "alice", "demo")));
        assert!(driver.recognize_remote("https://github.com/alice/demo.git").is_none());
        let pr = driver.parse_change_request_url("https://codeberg.org/alice/demo/pulls/42");
        assert_eq!(pr.as_ref().map(|(_, n)| *n), Some(42));
        let self_hosted = parse_forgejo_change_request_url(
            "https://git.corp.test/team/app/pulls/9", &["git.corp.test".into()]);
        assert_eq!(self_hosted.as_ref().map(|(r, n)| (r.host.as_str(), *n)), Some(("git.corp.test", 9)));
        assert_eq!(FORGEJO_MAX_OUTPUT_BYTES, 16 * 1024 * 1024);
    }

    #[test]
    fn resolves_keys_and_tea_logins_with_priority() -> Result<(), ScmError> {
        let keys = parse_forgejo_keys(r#"{"hosts":{"codeberg.org":{"type":"OAuth","token":"fj-tok"}},"aliases":{"cb.local":"codeberg.org"}}"#)?;
        let tea = parse_forgejo_logins(r#"[{"name":"cb","url":"https://codeberg.org","user":"alice","default":"true"}]"#);
        let from_keys = resolve_forgejo_credential("cb.local", None, Some(&keys), &tea, Some("env-tok"));
        assert_eq!(from_keys.as_ref().map(|c| (c.source.as_str(), c.token.as_str())), Some(("forgejo-cli", "fj-tok")));
        let from_settings = resolve_forgejo_credential("codeberg.org", Some("set-tok"), Some(&keys), &tea, None);
        assert_eq!(from_settings.as_ref().map(|c| (c.source.as_str(), c.username.as_deref())), Some(("settings", Some("alice"))));
        Ok(())
    }

    #[test]
    fn evaluates_required_check_globs_and_unsupported_patterns() {
        assert!(matches_context_glob("ci/*", "ci/linux/test"));
        assert!(!matches_context_glob("ci/?", "ci/ab"));
        let checks = vec![CiCheckRun { id: "1".into(), name: "ci/test".into(), status: "completed".into(), conclusion: Some("success".into()), details_url: None, required: false }];
        let marked = mark_required_checks(&checks, true, &["ci/*".into(), "lint".into()]);
        assert_eq!(marked.len(), 2);
        assert!(marked[0].required && marked[1].required && marked[1].status == "pending");
        let bad = mark_required_checks(&checks, true, &["ci/[a-z]".into()]);
        assert!(bad.iter().any(|c| c.id.starts_with("unsupported:") && c.status == "pending"));
    }

    #[test]
    fn maps_http_errors_and_pr_issue_json() -> Result<(), ScmError> {
        assert_eq!(ForgejoClient::map_http_status(StatusCode::TOO_MANY_REQUESTS, Some("5"), ""),
            ScmError::RateLimited { forge: "forgejo".into(), retry_after_ms: Some(5000) });
        let pr = parse_pull_request_json(&json!({"number":7,"title":"Fix","body":"b","state":"closed","merged":true,"head":{"ref":"f","sha":"abc"},"base":{"ref":"main"},"html_url":"https://codeberg.org/a/b/pulls/7","user":{"login":"u"}}))?;
        assert_eq!(pr.state, PullRequestState::Merged);
        let issue = parse_issue_json(&json!({"number":3,"title":"Bug","body":"","state":"open","html_url":"u","labels":[{"name":"bug"}]}))?;
        assert_eq!(issue.identifier, "#3");
        assert_eq!(issue.labels, vec!["bug"]);
        Ok(())
    }
}
