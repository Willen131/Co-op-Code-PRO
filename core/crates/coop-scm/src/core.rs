use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScmError {
    #[error("rate limited by {forge}: retry after {retry_after_ms:?} ms")]
    RateLimited {
        forge: String,
        retry_after_ms: Option<u64>,
    },
    #[error("authentication required for {forge}: {reason}")]
    AuthRequired { forge: String, reason: String },
    #[error("pull request is not open: {url}")]
    PullRequestNotOpen { url: String },
    #[error("subagents are forbidden from registering pull request watches")]
    WatchFromSubagent,
    #[error("path escapes allowed workspace root: {path}")]
    WorkspaceEscape { path: String },
    #[error("not found on {forge}: {resource}")]
    NotFound { forge: String, resource: String },
    #[error("invalid input for {forge}: {reason}")]
    InvalidInput { forge: String, reason: String },
    #[error("transport failure on {forge}: {detail}")]
    Transport { forge: String, detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScmCredential {
    pub host: String,
    pub token: String,
    pub username: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRepositoryRef {
    pub forge_kind: String,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub project: Option<String>,
    pub web_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
    Draft,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiCheckRun {
    pub id: String,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub details_url: Option<String>,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestSummary {
    pub forge_kind: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: PullRequestState,
    pub head_branch: String,
    pub base_branch: String,
    pub head_sha: String,
    pub web_url: String,
    pub author: Option<String>,
    pub checks: Vec<CiCheckRun>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestCreateRequest {
    pub title: String,
    pub body: String,
    pub head_branch: String,
    pub base_branch: String,
    pub draft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestMergeRequest {
    pub number: u64,
    pub method: String,
    pub expected_head_sha: Option<String>,
    pub commit_title: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueState {
    Open,
    InProgress,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueSummary {
    pub tracker_kind: String,
    pub identifier: String,
    pub title: String,
    pub body: String,
    pub state: IssueState,
    pub web_url: String,
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueCreateRequest {
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub team_id: Option<String>,
}

pub trait ForgeDriver: Send + Sync {
    fn kind(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn recognize_remote(&self, remote_url: &str) -> Option<RemoteRepositoryRef>;
    fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)>;
    fn supports_issues(&self) -> bool {
        true
    }
}

pub trait StandaloneIssueTracker: Send + Sync {
    fn kind(&self) -> &'static str;
    fn display_name(&self) -> &'static str;
    fn parse_issue_url(&self, url: &str) -> Option<(String, String)>;
}

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;

pub const MAX_ERROR_TRANSPORT_VALUE_LENGTH: usize = 256;
pub const RATE_LIMIT_FALLBACK_COOLDOWN_MS: u64 = 30_000;
pub const RATE_LIMIT_MAX_FALLBACK_COOLDOWN_MS: u64 = 15 * 60_000;
pub const PROBE_CACHE_CAPACITY: usize = 2_048;
pub const PROBE_CACHE_TTL_MS: u64 = 5_000;
pub const UNKNOWN_REMOTE_CACHE_CAPACITY: usize = 512;
pub const UNKNOWN_REMOTE_CACHE_TTL_MS: u64 = 5 * 60_000;

pub const DISPLAY_ORDER: [&str; 7] = [
    "github", "cursor-origin", "gitlab", "gitcafe", "forgejo", "bitbucket", "azure-devops",
];
pub const CHANGE_REQUEST_CLAIM_ORDER: [&str; 3] = ["gitcafe", "cursor-origin", "azure-devops"];
pub const REMOTE_RECOGNITION_ORDER: [&str; 7] = [
    "gitcafe", "cursor-origin", "forgejo", "github", "gitlab", "azure-devops", "bitbucket",
];

pub fn now_epoch_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub fn transport_safe_scm_error_value(raw: &str) -> String {
    let printable: String = raw
        .chars()
        .map(|ch| if (ch as u32) < 32 || ch as u32 == 127 { ' ' } else { ch })
        .collect();
    let normalized = printable.split_whitespace().collect::<Vec<_>>().join(" ");
    strip_url_secrets(&normalized).chars().take(MAX_ERROR_TRANSPORT_VALUE_LENGTH).collect()
}

fn strip_url_secrets(input: &str) -> String {
    use std::sync::LazyLock;
    use regex::Regex;

    // Errors often contain several URLs embedded in prose or JSON. Remove
    // userinfo before truncation, even when the '@' is beyond the output cap.
    static USERINFO: LazyLock<Result<Regex, regex::Error>> =
        LazyLock::new(|| Regex::new(r#"//[^\s/?#"<>\x5c]*@"#));
    static QUERY: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(r#"(//[^\s?#"<>]*)[?#][^\s"<>]*"#)
    });
    let (Ok(userinfo), Ok(query)) = (&*USERINFO, &*QUERY) else {
        return "[redacted]".into();
    };
    let clean = userinfo.replace_all(input, "//");
    query.replace_all(&clean, "$1").into_owned()
}

pub fn parse_remote_host_and_path(remote_url: &str) -> Option<(String, String)> {
    let remote = remote_url.trim();
    if remote.is_empty() { return None; }
    let lower = remote.to_ascii_lowercase();
    let is_scheme = ["ssh://", "https://", "http://", "git://"].iter().any(|p| lower.starts_with(p));
    let (host, raw_path) = if is_scheme {
        let clean = remote.split_once("://")?.1.split(['?', '#']).next()?;
        let (auth, path) = clean.split_once('/')?;
        (strip_port(auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(auth))?, path)
    } else {
        let (left, path) = remote.split_once(':')?;
        if path.starts_with(':') || left.contains('/') || left.contains('\\') { return None; }
        let h = left.rsplit_once('@').map(|(_, h)| h).unwrap_or(left);
        if h.len() < 2 { return None; }
        (strip_port(h)?, path)
    };
    let p = raw_path.trim().trim_matches('/');
    let path = p.strip_suffix(".git").unwrap_or(p).trim();
    if path.is_empty() || !path.contains('/') || path.split_whitespace().count() > 1 { return None; }
    Some((host.to_ascii_lowercase(), path.to_string()))
}

fn strip_port(host_port: &str) -> Option<&str> {
    let trimmed = host_port.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) { return None; }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let host = &rest[..rest.find(']')?];
        return (!host.is_empty()).then_some(host);
    }
    let host = trimmed.split_once(':').map(|(h, _)| h).unwrap_or(trimmed);
    (!host.is_empty()).then_some(host)
}

pub fn normalize_host(host: &str) -> String { host.trim().to_ascii_lowercase() }

pub fn fallback_cooldown_ms(attempt: u32) -> u64 {
    let shift = attempt.saturating_sub(1).min(10);
    RATE_LIMIT_FALLBACK_COOLDOWN_MS.saturating_mul(1u64 << shift).min(RATE_LIMIT_MAX_FALLBACK_COOLDOWN_MS)
}

pub fn retry_at_from_header(value: Option<&str>, now_ms: u64) -> Option<u64> {
    let normalized = value?.trim();
    if normalized.is_empty() { return None; }
    if normalized.bytes().all(|b| b.is_ascii_digit()) {
        return now_ms.checked_add(normalized.parse::<u64>().ok()?.checked_mul(1_000)?);
    }
    let parsed = parse_http_date_ms(normalized)?;
    (parsed > now_ms).then_some(parsed)
}

fn parse_http_date_ms(raw: &str) -> Option<u64> {
    let cleaned = raw.trim().replace(',', " ");
    let parts: Vec<&str> = cleaned.split_whitespace().collect();
    if parts.len() < 5 { return None; }
    let off = usize::from(parts[0].bytes().all(|b| b.is_ascii_alphabetic()));
    let day: u64 = parts.get(off)?.parse().ok()?;
    let month: u32 = match parts.get(off + 1)?.to_ascii_lowercase().as_str() {
        "jan" => 1, "feb" => 2, "mar" => 3, "apr" => 4, "may" => 5, "jun" => 6,
        "jul" => 7, "aug" => 8, "sep" => 9, "oct" => 10, "nov" => 11, "dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.get(off + 2)?.parse().ok()?;
    let tp: Vec<&str> = parts.get(off + 3)?.split(':').collect();
    if tp.len() != 3 { return None; }
    let (h, m, s): (u64, u64, u64) = (tp[0].parse().ok()?, tp[1].parse().ok()?, tp[2].parse().ok()?);
    if !(1..=31).contains(&day) || h > 23 || m > 59 || s > 60 || year < 1970 { return None; }
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month as u64 - 3 } else { month as u64 + 9 };
    let days = era * 146_097 + (yoe * 365 + yoe / 4 - yoe / 100 + (153 * mp + 2) / 5 + day - 1) as i64 - 719_468;
    if days < 0 { return None; }
    (days as u64).checked_mul(86_400)?.checked_add(h * 3_600 + m * 60 + s)?.checked_mul(1_000)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RateLimitKey { pub forge_kind: String, pub host: String, pub credential_scope: String }

impl RateLimitKey {
    pub fn new(forge_kind: &str, host: &str, credential_scope: &str) -> Self {
        Self { forge_kind: forge_kind.to_string(), host: normalize_host(host), credential_scope: credential_scope.to_string() }
    }
}

#[derive(Debug, Clone, Copy)]
struct RateLimitEntry { attempt: u32, generation: u64, retry_at_ms: u64 }

#[derive(Debug, Default)]
pub struct SourceControlRateLimit {
    entries: Mutex<HashMap<RateLimitKey, RateLimitEntry>>,
}

impl SourceControlRateLimit {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check(
        &self,
        forge_kind: &str,
        host: &str,
        credential_scope: &str,
        interactive: bool,
        now_ms: u64,
    ) -> Result<u64, ScmError> {
        let key = RateLimitKey::new(forge_kind, host, credential_scope);
        let guard = self.entries.lock();
        if let Some(entry) = guard.get(&key) {
            if entry.retry_at_ms > now_ms && !interactive {
                return Err(ScmError::RateLimited {
                    forge: forge_kind.to_string(),
                    retry_after_ms: Some(entry.retry_at_ms.saturating_sub(now_ms)),
                });
            }
            return Ok(entry.generation);
        }
        Ok(0)
    }

    pub fn record_rate_limit(
        &self,
        forge_kind: &str,
        host: &str,
        credential_scope: &str,
        lease: u64,
        retry_at_ms: Option<u64>,
        now_ms: u64,
    ) {
        let key = RateLimitKey::new(forge_kind, host, credential_scope);
        let mut guard = self.entries.lock();
        let previous = guard.get(&key).copied();
        if let Some(prev) = previous
            && prev.generation > lease
        {
            if prev.retry_at_ms <= now_ms && retry_at_ms.is_none_or(|t| t <= now_ms) {
                return;
            }
            let next_retry = match retry_at_ms {
                Some(t) if t > prev.retry_at_ms => t,
                _ => return,
            };
            guard.insert(key, RateLimitEntry { retry_at_ms: next_retry, ..prev });
            return;
        }
        let attempt = previous.map(|p| p.attempt.saturating_add(1)).unwrap_or(1);
        let proposed = match retry_at_ms {
            Some(t) if t > now_ms => t,
            _ => now_ms.saturating_add(fallback_cooldown_ms(attempt)),
        };
        let next_retry = match previous {
            Some(prev) if prev.retry_at_ms > now_ms => prev.retry_at_ms.max(proposed),
            _ => proposed,
        };
        let generation = previous.map(|p| p.generation).unwrap_or(0).max(lease).saturating_add(1);
        guard.insert(key, RateLimitEntry { attempt, generation, retry_at_ms: next_retry });
    }

    pub fn record_success(
        &self,
        forge_kind: &str,
        host: &str,
        credential_scope: &str,
        lease: u64,
        now_ms: u64,
    ) {
        let key = RateLimitKey::new(forge_kind, host, credential_scope);
        let mut guard = self.entries.lock();
        if let Some(prev) = guard.get(&key).copied()
            && prev.generation == lease
            && prev.retry_at_ms <= now_ms
        {
            guard.insert(key, RateLimitEntry { attempt: 0, generation: prev.generation, retry_at_ms: 0 });
        }
    }
}

struct BoundedTtlCache<V> { capacity: usize, ttl_ms: u64, entries: HashMap<String, (V, u64)>, order: VecDeque<String> }

impl<V: Clone> BoundedTtlCache<V> {
    fn new(capacity: usize, ttl_ms: u64) -> Self {
        Self { capacity, ttl_ms, entries: HashMap::new(), order: VecDeque::new() }
    }
    fn get(&mut self, key: &str, now_ms: u64) -> Option<V> {
        let (val, exp) = self.entries.get(key)?;
        if *exp <= now_ms {
            self.entries.remove(key);
            self.order.retain(|k| k != key);
            return None;
        }
        Some(val.clone())
    }
    fn insert(&mut self, key: String, value: V, now_ms: u64) {
        if self.capacity == 0 { return; }
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= self.capacity {
                let Some(oldest) = self.order.pop_front() else { break };
                self.entries.remove(&oldest);
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, (value, now_ms.saturating_add(self.ttl_ms)));
    }
    fn len(&self) -> usize { self.entries.len() }
    fn clear(&mut self) { self.entries.clear(); self.order.clear(); }
}

pub struct SourceControlProviderRegistry {
    drivers: Vec<Arc<dyn ForgeDriver>>,
    probe_cache: Mutex<BoundedTtlCache<Option<RemoteRepositoryRef>>>,
    unknown_remote_cache: Mutex<BoundedTtlCache<String>>,
}

impl SourceControlProviderRegistry {
    pub fn new(drivers: Vec<Arc<dyn ForgeDriver>>) -> Self {
        Self {
            drivers,
            probe_cache: Mutex::new(BoundedTtlCache::new(PROBE_CACHE_CAPACITY, PROBE_CACHE_TTL_MS)),
            unknown_remote_cache: Mutex::new(BoundedTtlCache::new(
                UNKNOWN_REMOTE_CACHE_CAPACITY,
                UNKNOWN_REMOTE_CACHE_TTL_MS,
            )),
        }
    }

    pub fn get(&self, kind: &str) -> Option<Arc<dyn ForgeDriver>> { self.drivers.iter().find(|d| d.kind() == kind).cloned() }

    pub fn drivers_in_display_order(&self) -> Vec<Arc<dyn ForgeDriver>> {
        let mut out: Vec<_> = DISPLAY_ORDER.iter().filter_map(|k| self.get(k)).collect();
        out.extend(self.drivers.iter().filter(|d| !DISPLAY_ORDER.contains(&d.kind())).cloned());
        out
    }

    pub fn recognize_remote(&self, remote_url: &str) -> Option<RemoteRepositoryRef> { self.recognize_remote_at(remote_url, now_epoch_ms()) }

    pub fn recognize_remote_at(&self, remote_url: &str, now_ms: u64) -> Option<RemoteRepositoryRef> {
        let key = remote_url.trim().to_string();
        if key.is_empty() { return None; }
        if let Some(cached) = self.probe_cache.lock().get(&key, now_ms) { return cached; }
        if self.unknown_remote_cache.lock().get(&key, now_ms).is_some() { return None; }
        let found = self.recognize_uncached(&key);
        self.probe_cache.lock().insert(key.clone(), found.clone(), now_ms);
        if found.is_none() { self.unknown_remote_cache.lock().insert(key.clone(), key, now_ms); }
        found
    }

    fn recognize_uncached(&self, remote_url: &str) -> Option<RemoteRepositoryRef> {
        for kind in REMOTE_RECOGNITION_ORDER {
            if let Some(d) = self.get(kind) && let Some(r) = d.recognize_remote(remote_url) { return Some(r); }
        }
        self.drivers.iter().filter(|d| !REMOTE_RECOGNITION_ORDER.contains(&d.kind())).find_map(|d| d.recognize_remote(remote_url))
    }

    pub fn parse_change_request_url(&self, url: &str) -> Option<(RemoteRepositoryRef, u64)> {
        for kind in CHANGE_REQUEST_CLAIM_ORDER {
            if let Some(d) = self.get(kind) && let Some(p) = d.parse_change_request_url(url) { return Some(p); }
        }
        self.drivers_in_display_order().into_iter().filter(|d| !CHANGE_REQUEST_CLAIM_ORDER.contains(&d.kind())).find_map(|d| d.parse_change_request_url(url))
    }

    pub fn select_provider_context(&self, remotes: &[(&str, &str)]) -> Option<(String, String, RemoteRepositoryRef)> {
        let candidates: Vec<_> = remotes.iter().filter_map(|(n, u)| self.recognize_remote(u).map(|r| ((*n).to_string(), (*u).to_string(), r))).collect();
        candidates.iter().find(|(n, _, _)| n == "origin").cloned().or_else(|| candidates.into_iter().next())
    }

    pub fn cache_stats(&self) -> (usize, usize) { (self.probe_cache.lock().len(), self.unknown_remote_cache.lock().len()) }
    pub fn clear_caches(&self) { self.probe_cache.lock().clear(); self.unknown_remote_cache.lock().clear(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockDriver {
        kind: &'static str,
        match_host: &'static str,
        calls: Arc<AtomicUsize>,
    }

    impl ForgeDriver for MockDriver {
        fn kind(&self) -> &'static str {
            self.kind
        }
        fn display_name(&self) -> &'static str {
            self.kind
        }
        fn recognize_remote(&self, remote_url: &str) -> Option<RemoteRepositoryRef> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let (host, path) = parse_remote_host_and_path(remote_url)?;
            if !host.contains(self.match_host) {
                return None;
            }
            let (owner, repo) = path.split_once('/')?;
            Some(RemoteRepositoryRef {
                forge_kind: self.kind.to_string(),
                host: host.clone(),
                owner: owner.to_string(),
                repo: repo.to_string(),
                project: None,
                web_url: format!("https://{host}/{owner}/{repo}"),
            })
        }
        fn parse_change_request_url(&self, _url: &str) -> Option<(RemoteRepositoryRef, u64)> {
            None
        }
    }

    #[test]
    fn embedded_urls_are_sanitized_before_truncation() {
        let raw = "GET https://user:p@ss@host/path?token=abc#frag failed\nnext ssh://bob@repo:22/r#secret";
        assert_eq!(transport_safe_scm_error_value(raw), "GET https://host/path failed next ssh://repo:22/r");
        let long = format!("failed for HTTPS://a:{}@host/path?key=value", "Z".repeat(500));
        assert_eq!(transport_safe_scm_error_value(&long), "failed for HTTPS://host/path");
        assert_eq!(transport_safe_scm_error_value(r#"{"url":"https://u:t@host/r?x=y","to":"//a:b@other/file#key"}"#),
            r#"{"url":"https://host/r","to":"//other/file"}"#);
    }

    #[test]
    fn transport_safe_strips_creds_query_fragment_and_truncates() {
        let raw = "https://user:secret@github.com/org/repo?token=abc#frag\n\t";
        assert_eq!(transport_safe_scm_error_value(raw), "https://github.com/org/repo");
        let long = "a".repeat(320);
        assert_eq!(transport_safe_scm_error_value(&long).chars().count(), 256);
    }

    #[test]
    fn rate_limit_retry_after_backoff_and_interactive_bypass() {
        let rl = SourceControlRateLimit::new();
        assert_eq!(retry_at_from_header(Some("45"), 1_000), Some(46_000));
        assert_eq!(fallback_cooldown_ms(1), 30_000);
        assert_eq!(fallback_cooldown_ms(6), 900_000);
        assert_eq!(fallback_cooldown_ms(20), 900_000);
        let http_date = "Wed, 21 Oct 2015 07:28:00 GMT";
        assert!(retry_at_from_header(Some(http_date), 1_000).is_some());

        let lease = rl.check("github", "GitHub.COM", "s1", false, 1_000).ok();
        assert_eq!(lease, Some(0));
        rl.record_rate_limit("github", "github.com", "s1", 0, None, 1_000);
        assert!(rl.check("github", "github.com", "s1", false, 2_000).is_err());
        assert_eq!(rl.check("github", "github.com", "s1", true, 2_000).ok(), Some(1));
        assert_eq!(rl.check("github", "github.com", "s2", false, 2_000).ok(), Some(0));
        rl.record_success("github", "github.com", "s1", 1, 32_000);
        assert!(rl.check("github", "github.com", "s1", false, 32_000).is_ok());
    }

    #[test]
    fn registry_order_and_caches() {
        let gh_calls = Arc::new(AtomicUsize::new(0));
        let fj_calls = Arc::new(AtomicUsize::new(0));
        let reg = SourceControlProviderRegistry::new(vec![
            Arc::new(MockDriver { kind: "github", match_host: "github", calls: gh_calls.clone() }),
            Arc::new(MockDriver { kind: "forgejo", match_host: "gitea", calls: fj_calls.clone() }),
        ]);
        let r = reg.recognize_remote_at("git@gitea.github.example:a/b.git", 100);
        assert_eq!(r.map(|x| x.forge_kind), Some("forgejo".to_string()));
        assert_eq!(fj_calls.load(Ordering::SeqCst), 1);
        assert_eq!(gh_calls.load(Ordering::SeqCst), 0);
        assert!(reg.recognize_remote_at("git@gitea.github.example:a/b.git", 4_000).is_some());
        assert_eq!(fj_calls.load(Ordering::SeqCst), 1);
        assert!(reg.recognize_remote_at("https://unknown.invalid/a/b", 100).is_none());
        let calls_after_first_miss = fj_calls.load(Ordering::SeqCst);
        assert!(reg.recognize_remote_at("https://unknown.invalid/a/b", 60_000).is_none());
        assert_eq!(fj_calls.load(Ordering::SeqCst), calls_after_first_miss);
        assert_eq!(reg.cache_stats(), (1, 1));
    }
}
