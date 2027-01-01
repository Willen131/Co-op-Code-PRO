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
    now_epoch_ms, parse_remote_host_and_path, retry_at_from_header, transport_safe_scm_error_value,
};

pub const GITHUB_API_TIMEOUT_MS: u64 = 30_000;
pub const GITHUB_MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub const GITHUB_TOKEN_TTL_MS: u64 = 5 * 60_000;
pub const GITHUB_MISSING_TOKEN_TTL_MS: u64 = 10_000;
pub const GITHUB_API_VERSION: &str = "2022-11-28";
pub const RESERVE_RATIO: f64 = 0.10;

pub struct GitHubForgeDriver;

impl ForgeDriver for GitHubForgeDriver {
    fn kind(&self) -> &'static str {
        "github"
    }
    fn display_name(&self) -> &'static str {
        "GitHub"
    }
    fn recognize_remote(&self, remote_url: &str) -> Option<RemoteRepositoryRef> {
        let (host, path) = parse_remote_host_and_path(remote_url)?;
        if !is_github_host(&host) {
            return None;
        }
        let (owner, repo) = split_owner_repo(&path)?;
        Some(RemoteRepositoryRef {
            forge_kind: "github".into(),
            host: host.clone(),
            owner: owner.into(),
            repo: repo.into(),
            project: None,
            web_url: format!("https://{host}/{owner}/{repo}"),
        })
    }
    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> {
        let t = url.trim();
        let after = t
            .strip_prefix("https://")
            .or_else(|| t.strip_prefix("http://"))?;
        let (hp, rest) = after.split(['?', '#']).next()?.split_once('/')?;
        let host = hp
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(hp)
            .split(':')
            .next()?
            .to_ascii_lowercase();
        let parts: Vec<&str> = rest.split('/').collect();
        if host.is_empty() || parts.len() < 4 || parts[2] != "pull" {
            return None;
        }
        let (owner, repo) = (parts[0], parts[1]);
        if !is_valid_repo_segment(owner) || !is_valid_repo_segment(repo) {
            return None;
        }
        let number = parts[3].parse::<u64>().ok().filter(|n| *n > 0)?;
        Some((
            RemoteRepositoryRef {
                forge_kind: "github".into(),
                host: host.clone(),
                owner: owner.into(),
                repo: repo.into(),
                project: None,
                web_url: format!("https://{host}/{owner}/{repo}"),
            },
            number,
        ))
    }
}

pub fn is_github_host(hostname: &str) -> bool {
    let host = normalize_host(hostname);
    host == "github.com" || host.ends_with(".ghe.com") || host.split('.').any(|l| l == "github")
}

pub fn is_valid_github_hostname(host: &str) -> bool {
    let (name, port) = host
        .split_once(':')
        .map(|(n, p)| (n, Some(p)))
        .unwrap_or((host, None));
    if name.is_empty() || name.starts_with('.') || name.ends_with('.') {
        return false;
    }
    let labels_ok = name.split('.').all(|l| {
        !l.is_empty()
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    labels_ok
        && port
            .is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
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
    pub fn new() -> Self {
        Self::default()
    }

    pub fn admit(
        &self,
        host: &str,
        resource: &str,
        credential_scope: &str,
        allow_reserve: bool,
        now_ms: u64,
    ) -> Result<(), ScmError> {
        let key = (
            normalize_host(host),
            resource.to_string(),
            credential_scope.to_string(),
        );
        let guard = self.snapshots.lock();
        let Some(snap) = guard.get(&key) else {
            return Ok(());
        };
        if snap.reset_at_ms <= now_ms {
            return Ok(());
        }
        let floor = if allow_reserve {
            1.0
        } else {
            (snap.limit as f64) * RESERVE_RATIO
        };
        if (snap.remaining as f64) >= floor {
            return Ok(());
        }
        Err(ScmError::RateLimited {
            forge: "github".to_string(),
            retry_after_ms: Some(snap.reset_at_ms.saturating_sub(now_ms)),
        })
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
        let (Some(res), Some(lim), Some(rem), Some(rst)) = (res, lim, rem, rst) else {
            return;
        };
        if res.is_empty() || lim == 0 {
            return;
        }
        let reset_at_ms = rst.saturating_mul(1_000);
        let key = (
            normalize_host(host),
            res.to_string(),
            credential_scope.to_string(),
        );
        let mut guard = self.snapshots.lock();
        if let Some(prev) = guard.get(&key)
            && reset_at_ms < prev.reset_at_ms
        {
            return;
        }
        guard.insert(
            key,
            QuotaSnapshot {
                limit: lim,
                remaining: rem,
                reset_at_ms,
            },
        );
    }
}

#[derive(Debug, Clone)]
struct CachedCliToken {
    credential: Option<ScmCredential>,
    expires_at_ms: u64,
}

#[derive(Debug, Default)]
pub struct GitHubCredentialResolver {
    cli_fetch: tokio::sync::Mutex<()>,
    cli_cache: Mutex<HashMap<String, CachedCliToken>>,
}

impl GitHubCredentialResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn resolve_env_token(host: &str, env_map: &HashMap<String, String>) -> Option<String> {
        let host = normalize_host(host);
        if !is_valid_github_hostname(&host) {
            return None;
        }
        let is_dotcom = host == "github.com" || host.ends_with(".ghe.com");
        let names: &[&str] = if is_dotcom {
            &["GH_TOKEN", "GITHUB_TOKEN"]
        } else if env_map
            .get("GH_HOST")
            .is_some_and(|h| normalize_host(h) == host)
        {
            &["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
        } else {
            &[]
        };
        names.iter().find_map(|n| {
            env_map
                .get(*n)
                .map(|v| v.trim().to_string())
                .filter(|s| !s.is_empty())
        })
    }

    pub fn resolve_with_priority(
        host: &str,
        settings_token: Option<&str>,
        app_token: Option<&str>,
        env_map: &HashMap<String, String>,
        cli_fallback: impl FnOnce() -> Option<String>,
    ) -> Result<ScmCredential, ScmError> {
        let normalized = normalize_host(host);
        if !is_valid_github_hostname(&normalized) {
            return Err(ScmError::InvalidInput {
                forge: "github".into(),
                reason: "invalid GitHub hostname".into(),
            });
        }
        let mk = |t: String, source: &str| ScmCredential {
            host: normalized.clone(),
            token: t,
            username: None,
            source: source.into(),
        };
        if let Some(t) = settings_token.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(mk(t.into(), "settings"));
        }
        if let Some(t) = app_token.map(str::trim).filter(|s| !s.is_empty()) {
            return Ok(mk(t.into(), "app"));
        }
        if let Some(t) = Self::resolve_env_token(&normalized, env_map) {
            return Ok(mk(t, "env"));
        }
        if let Some(t) = cli_fallback()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            return Ok(mk(t, "gh"));
        }
        Err(ScmError::AuthRequired {
            forge: "github".into(),
            reason: format!(
                "no GitHub credential for {normalized}; run `gh auth login --hostname {normalized}`"
            ),
        })
    }

    pub async fn resolve(
        &self,
        host: &str,
        settings_token: Option<&str>,
        app_token: Option<&str>,
    ) -> Result<ScmCredential, ScmError> {
        let normalized = normalize_host(host);
        if !is_valid_github_hostname(&normalized) {
            return Err(ScmError::InvalidInput {
                forge: "github".into(),
                reason: "invalid GitHub hostname".into(),
            });
        }
        let env_map = [
            "GH_HOST",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
        ]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect();
        if let Ok(cred) =
            Self::resolve_with_priority(&normalized, settings_token, app_token, &env_map, || None)
        {
            return Ok(cred);
        }
        // Concurrent RPCs share one CLI lookup, including negative results.
        let _guard = self.cli_fetch.lock().await;
        let now_ms = now_epoch_ms();
        if let Some(cached) = self.cli_cache.lock().get(&normalized).cloned()
            && cached.expires_at_ms > now_ms
        {
            return cached.credential.ok_or_else(|| ScmError::AuthRequired {
                forge: "github".into(),
                reason: format!("no GitHub CLI token for {normalized}"),
            });
        }
        let fetched = fetch_gh_cli_token(&normalized).await;
        let ttl = if fetched.is_some() {
            GITHUB_TOKEN_TTL_MS
        } else {
            GITHUB_MISSING_TOKEN_TTL_MS
        };
        let cred = fetched.map(|token| ScmCredential {
            host: normalized.clone(),
            token,
            username: None,
            source: "gh".into(),
        });
        self.cli_cache.lock().insert(
            normalized.clone(),
            CachedCliToken {
                credential: cred.clone(),
                expires_at_ms: now_ms.saturating_add(ttl),
            },
        );
        cred.ok_or_else(|| ScmError::AuthRequired {
            forge: "github".into(),
            reason: format!("no GitHub CLI token for {normalized}"),
        })
    }

    pub fn invalidate(&self, host: &str) {
        self.cli_cache.lock().remove(&normalize_host(host));
    }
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

#[path = "github_http.rs"]
mod http;
pub use http::{GitHubClient, GitHubSession};

#[path = "github_api.rs"]
mod api;
pub use api::{parse_check_run_json, parse_issue_json, parse_pr_json};

fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
        .collect()
}

fn is_secondary_rate_limited(status: StatusCode, headers: &[(&str, &str)]) -> bool {
    status == StatusCode::FORBIDDEN
        && headers.iter().any(|(k, v)| {
            (k.eq_ignore_ascii_case("x-ratelimit-remaining") && v.trim() == "0")
                || k.eq_ignore_ascii_case("retry-after")
        })
}

async fn read_capped_bytes(
    resp: &mut reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, ScmError> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| ScmError::Transport {
        forge: "github".to_string(),
        detail: transport_safe_scm_error_value(&e.to_string()),
    })? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ScmError::Transport {
                forge: "github".to_string(),
                detail: "response exceeded 8 MiB cap".to_string(),
            });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_and_pr_url_recognition() {
        let drv = GitHubForgeDriver;
        let r = drv.recognize_remote("git@github.com:acme/app.git");
        assert_eq!(
            r.as_ref().map(|x| x.web_url.as_str()),
            Some("https://github.com/acme/app")
        );
        assert!(
            drv.recognize_remote("https://gitlab.com/acme/app.git")
                .is_none()
        );
        let parsed = drv.parse_change_request_url("https://ghes.internal/acme/app/pull/42?diff=1");
        assert_eq!(
            parsed.map(|(x, n)| (x.host, n)),
            Some(("ghes.internal".to_string(), 42))
        );
        assert_eq!(github_api_base_url("github.com"), "https://api.github.com");
        assert_eq!(
            github_api_base_url("corp.ghe.com"),
            "https://api.corp.ghe.com"
        );
        assert_eq!(
            github_api_base_url("git.acme.dev"),
            "https://git.acme.dev/api/v3"
        );
    }

    #[test]
    fn quota_reserves_ten_percent_for_interactive() {
        let quota = GitHubQuota::new();
        quota.observe(
            "github.com",
            "fp",
            &[
                ("x-ratelimit-resource", "core"),
                ("x-ratelimit-limit", "5000"),
                ("x-ratelimit-remaining", "400"),
                ("x-ratelimit-reset", "100"),
            ],
        );
        assert!(
            quota
                .admit("github.com", "core", "fp", false, 50_000)
                .is_err()
        );
        assert!(
            quota
                .admit("github.com", "core", "fp", true, 50_000)
                .is_ok()
        );
        assert!(
            quota
                .admit("github.com", "core", "fp", false, 100_000)
                .is_ok()
        );
    }

    #[test]
    fn credential_priority_and_enterprise_env_scoping() {
        let mut env = HashMap::new();
        env.insert("GH_TOKEN".to_string(), "env_tok".to_string());
        env.insert("GH_HOST".to_string(), "ghes.acme.dev".to_string());
        env.insert("GH_ENTERPRISE_TOKEN".to_string(), "ent_tok".to_string());
        let c1 = GitHubCredentialResolver::resolve_with_priority(
            "github.com",
            Some("set"),
            Some("app"),
            &env,
            || Some("cli".into()),
        );
        assert_eq!(
            c1.ok().map(|c| (c.source, c.token)),
            Some(("settings".into(), "set".into()))
        );
        let c2 = GitHubCredentialResolver::resolve_with_priority(
            "github.com",
            None,
            Some("app"),
            &env,
            || Some("cli".into()),
        );
        assert_eq!(c2.ok().map(|c| c.source), Some("app".into()));
        let c3 =
            GitHubCredentialResolver::resolve_with_priority("github.com", None, None, &env, || {
                Some("cli".into())
            });
        assert_eq!(
            c3.ok().map(|c| (c.source, c.token)),
            Some(("env".into(), "env_tok".into()))
        );
        let c4 = GitHubCredentialResolver::resolve_with_priority(
            "ghes.acme.dev",
            None,
            None,
            &env,
            || None,
        );
        assert_eq!(c4.ok().map(|c| c.token), Some("ent_tok".into()));
        let c5 = GitHubCredentialResolver::resolve_with_priority(
            "other.example",
            None,
            None,
            &env,
            || Some("cli".into()),
        );
        assert_eq!(
            c5.ok().map(|c| (c.source, c.token)),
            Some(("gh".into(), "cli".into()))
        );
        assert!(!is_valid_github_hostname("evil.com/path"));
    }

    #[test]
    fn parsers_handle_pr_issue_and_checks() {
        let pr = parse_pr_json(
            &json!({"number":7,"title":"T","state":"open","draft":true,"head":{"ref":"h","sha":"abc"},"base":{"ref":"main"},"html_url":"u","user":{"login":"me"}}),
        );
        assert_eq!(
            pr.map(|p| (p.number, p.state, p.head_sha)),
            Some((7, PullRequestState::Draft, "abc".into()))
        );
        let iss = parse_issue_json(
            &json!({"number":3,"title":"I","state":"closed","labels":[{"name":"bug"}]}),
        );
        assert_eq!(
            iss.map(|i| (i.identifier, i.state, i.labels)),
            Some(("#3".into(), IssueState::Closed, vec!["bug".into()]))
        );
        let chk = parse_check_run_json(
            &json!({"id":99,"name":"ci","status":"completed","conclusion":"success"}),
        );
        assert_eq!(
            chk.map(|c| (c.id, c.conclusion)),
            Some(("99".into(), Some("success".into())))
        );
    }
}
