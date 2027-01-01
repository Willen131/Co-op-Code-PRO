use super::*;
use reqwest::header;
use std::{collections::VecDeque, time::Instant};

#[derive(Clone)]
struct CachedGet {
    key: (String, String, String),
    etag: header::HeaderValue,
    data: Arc<[u8]>,
    stored: Instant,
}

fn transport(detail: &str) -> ScmError {
    ScmError::Transport {
        forge: "github".into(),
        detail: detail.into(),
    }
}

fn credential_origin_matches(host: &str, raw: &str) -> bool {
    let host = normalize_host(host);
    if !is_valid_github_hostname(&host) {
        return false;
    }
    let Ok(target) = reqwest::Url::parse(raw) else {
        return false;
    };
    target.scheme() == "https"
        && target.username().is_empty()
        && target.password().is_none()
        && [github_api_base_url(&host), format!("https://{host}")]
            .iter()
            .any(|base| reqwest::Url::parse(base).is_ok_and(|url| url.origin() == target.origin()))
}

fn is_actions_blob(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.host_str().is_some_and(|s| {
            s.ends_with(".blob.core.windows.net") || s.ends_with(".actions.githubusercontent.com")
        })
}

/// Keep one credential across account verification and any following mutation.
pub struct GitHubSession {
    client: Arc<GitHubClient>,
    credential: ScmCredential,
    base: String,
}

impl GitHubSession {
    pub async fn open() -> Result<Self, ScmError> {
        let client = GitHubClient::shared()?;
        let credential = client.credentials.resolve("github.com", None, None).await?;
        Ok(Self {
            client,
            credential,
            base: github_api_base_url("github.com"),
        })
    }

    /// Isolated loopback fixture. Never resolves or shares real credentials.
    pub fn loopback(addr: std::net::SocketAddr) -> Result<Self, ScmError> {
        if !addr.ip().is_loopback() {
            return Err(transport("expected loopback"));
        }
        let mut client =
            GitHubClient::new(Default::default(), Default::default(), Default::default())?;
        client.http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| transport("fixture client unavailable"))?;
        Ok(Self {
            client: Arc::new(client),
            credential: ScmCredential {
                host: "github.com".into(),
                token: "fixture".into(),
                username: None,
                source: "fixture".into(),
            },
            base: format!("http://{addr}"),
        })
    }

    pub async fn request(
        &self,
        method: Method,
        repo: &str,
        path: &str,
        body: Option<&Value>,
        accept: &str,
        interactive: bool,
    ) -> Result<Vec<u8>, ScmError> {
        let url = match path {
            "graphql" | "user" => format!("{}/{path}", self.base),
            "" => format!("{}/repos/{repo}", self.base),
            _ => format!("{}/repos/{repo}/{path}", self.base),
        };
        let (status, bytes) = self
            .client
            .execute(&self.credential, method, &url, accept, body, interactive)
            .await?;
        if !status.is_success() {
            return Err(transport(&format!("HTTP {}", status.as_u16())));
        }
        Ok(bytes)
    }
}

pub struct GitHubClient {
    http: Client,
    cache: Mutex<VecDeque<CachedGet>>,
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
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Co-op-Code")
            .build()
            .map_err(|e| ScmError::Transport {
                forge: "github".to_string(),
                detail: transport_safe_scm_error_value(&e.to_string()),
            })?;
        Ok(Self {
            http,
            cache: Mutex::default(),
            quota,
            rate_limit,
            credentials,
            settings_token: None,
            app_token: None,
        })
    }

    pub fn with_tokens(
        mut self,
        settings_token: Option<String>,
        app_token: Option<String>,
    ) -> Self {
        self.settings_token = settings_token;
        self.app_token = app_token;
        self
    }

    pub fn shared() -> Result<Arc<Self>, ScmError> {
        static SHARED: std::sync::LazyLock<Result<Arc<GitHubClient>, ScmError>> =
            std::sync::LazyLock::new(|| {
                GitHubClient::new(Default::default(), Default::default(), Default::default())
                    .map(Arc::new)
            });
        SHARED
            .as_ref()
            .cloned()
            .map_err(|_| transport("GitHub client unavailable"))
    }

    pub(super) async fn request_bytes(
        &self,
        host: &str,
        method: Method,
        url: &str,
        accept: &str,
        body: Option<&Value>,
        interactive: bool,
    ) -> Result<(StatusCode, Vec<u8>), ScmError> {
        if !credential_origin_matches(host, url) {
            return Err(ScmError::InvalidInput {
                forge: "github".into(),
                reason: "URL outside the GitHub credential origin".into(),
            });
        }
        let cred = self
            .credentials
            .resolve(
                host,
                self.settings_token.as_deref(),
                self.app_token.as_deref(),
            )
            .await?;
        self.execute(&cred, method, url, accept, body, interactive)
            .await
    }

    async fn execute(
        &self,
        cred: &ScmCredential,
        method: Method,
        url: &str,
        accept: &str,
        body: Option<&Value>,
        interactive: bool,
    ) -> Result<(StatusCode, Vec<u8>), ScmError> {
        let host = &cred.host;
        let scope = credential_fingerprint(host, &cred.token);
        let now_ms = now_epoch_ms();
        let resource = if url.ends_with("/graphql") {
            "graphql"
        } else if url.contains("/search/") {
            "search"
        } else {
            "core"
        };
        self.quota
            .admit(host, resource, &scope, interactive, now_ms)?;
        let lease = self
            .rate_limit
            .check("github", host, &scope, interactive, now_ms)?;

        let key =
            (method == Method::GET && body.is_none() && url.len() <= 8192 && accept.len() <= 128)
                .then(|| (scope.clone(), url.to_owned(), accept.to_owned()));
        let prior = key.as_ref().and_then(|k| {
            self.cache
                .lock()
                .iter()
                .find(|v| v.key == *k && v.stored.elapsed() < Duration::from_secs(300))
                .cloned()
        });
        let mut req = self
            .http
            .request(method, url)
            .bearer_auth(&cred.token)
            .header("accept", accept)
            .header("x-github-api-version", GITHUB_API_VERSION);
        if let Some(entry) = &prior {
            req = req.header(header::IF_NONE_MATCH, entry.etag.clone());
        }
        if let Some(payload) = body {
            req = req.json(payload);
        }
        let mut resp = req.send().await.map_err(|e| ScmError::Transport {
            forge: "github".to_string(),
            detail: transport_safe_scm_error_value(&e.to_string()),
        })?;
        let status = resp.status();
        let pairs = header_pairs(resp.headers());
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        self.quota.observe(host, &scope, &refs);
        if status == StatusCode::TOO_MANY_REQUESTS || is_secondary_rate_limited(status, &refs) {
            let retry_after = refs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
                .map(|(_, v)| *v);
            let retry_at = retry_at_from_header(retry_after, now_epoch_ms());
            self.rate_limit.record_rate_limit(
                "github",
                host,
                &scope,
                lease,
                retry_at,
                now_epoch_ms(),
            );
            return Err(ScmError::RateLimited {
                forge: "github".to_string(),
                retry_after_ms: retry_at.map(|t| t.saturating_sub(now_epoch_ms())),
            });
        }
        if status == StatusCode::NOT_MODIFIED {
            let entry = prior.ok_or_else(|| transport("unexpected 304"))?;
            self.rate_limit
                .record_success("github", host, &scope, lease, now_epoch_ms());
            return Ok((StatusCode::OK, entry.data.to_vec()));
        }
        // Actions returns a signed blob URL. Never forward authorization or follow a second hop.
        if status.is_redirection()
            && key.is_some()
            && url.contains("/actions/jobs/")
            && url.ends_with("/logs")
        {
            let location = resp
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| reqwest::Url::parse(v).ok())
                .filter(is_actions_blob)
                .ok_or_else(|| transport("invalid Actions redirect"))?;
            let mut blob = self
                .http
                .get(location)
                .send()
                .await
                .map_err(|_| transport("Actions download failed"))?;
            return Ok((
                blob.status(),
                read_capped_bytes(&mut blob, GITHUB_MAX_RESPONSE_BYTES).await?,
            ));
        }
        if status == StatusCode::UNAUTHORIZED {
            if cred.source == "gh" {
                self.credentials.invalidate(host);
            }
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
        let bytes = read_capped_bytes(&mut resp, GITHUB_MAX_RESPONSE_BYTES).await?;
        if let Some(key) = key {
            let mut cache = self.cache.lock();
            cache.retain(|v| v.key != key);
            if status == StatusCode::OK
                && bytes.len() <= 256 * 1024
                && !resp
                    .headers()
                    .get_all(header::CACHE_CONTROL)
                    .iter()
                    .any(|v| {
                        v.to_str().is_ok_and(|s| {
                            s.split(',')
                                .any(|f| f.trim().eq_ignore_ascii_case("no-store"))
                        })
                    })
                && let Some(etag) = resp.headers().get(header::ETAG).filter(|v| v.len() <= 1024)
            {
                if cache.len() >= 64 {
                    cache.pop_front();
                }
                cache.push_back(CachedGet {
                    key,
                    etag: etag.clone(),
                    data: Arc::from(bytes.as_slice()),
                    stored: Instant::now(),
                });
            }
        }
        if status.is_success() {
            self.rate_limit
                .record_success("github", host, &scope, lease, now_epoch_ms());
        }
        Ok((status, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn media_rejects_foreign_origins_before_credential_resolution()
    -> Result<(), Box<dyn std::error::Error>> {
        let client = GitHubClient::new(Default::default(), Default::default(), Default::default())?
            .with_tokens(Some("test-token".into()), None);
        for raw in [
            "https://api.github.com.example.org/image",
            "https://api.github.com@other.example/image",
            "https://user:pw@github.com/image",
            "https://github.com:8443/image",
            "http://api.github.com/image",
            "https://raw.githubusercontent.com/image",
        ] {
            assert!(
                matches!(
                    client.fetch_media("github.com", raw, false).await,
                    Err(ScmError::InvalidInput { .. })
                ),
                "{raw}"
            );
        }
        assert!(credential_origin_matches(
            "github.com",
            "https://api.github.com/repos/a/b"
        ));
        assert!(credential_origin_matches(
            "acme.ghe.com",
            "https://api.acme.ghe.com/img"
        ));
        assert!(credential_origin_matches(
            "git.acme.dev:8443",
            "https://git.acme.dev:8443/img"
        ));
        assert!(!credential_origin_matches(
            "git.acme.dev:8443",
            "https://git.acme.dev/img"
        ));
        Ok(())
    }

    #[tokio::test]
    async fn conditional_get_is_scoped_by_representation_and_account()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut session = GitHubSession::loopback(listener.local_addr()?)?;
        let server = tokio::spawn(async move {
            for conditional in [false, true, false, false, false] {
                let (mut stream, _) = listener.accept().await?;
                let mut lines = BufReader::new(&mut stream).lines();
                let mut seen = false;
                while let Some(line) = lines.next_line().await? {
                    if line.is_empty() {
                        break;
                    }
                    seen |= line.eq_ignore_ascii_case("if-none-match: \"v1\"");
                }
                assert_eq!(seen, conditional);
                let response = if seen {
                    "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                };
                stream.write_all(response.as_bytes()).await?;
            }
            Ok::<_, std::io::Error>(())
        });
        for (method, accept) in [
            (Method::GET, "json"),
            (Method::GET, "json"),
            (Method::GET, "diff"),
            (Method::POST, "json"),
        ] {
            assert_eq!(
                session
                    .request(method, "a/b", "issues", None, accept, false)
                    .await?,
                b"ok"
            );
        }
        session.credential.token = "other".into();
        assert_eq!(
            session
                .request(Method::GET, "a/b", "issues", None, "json", false)
                .await?,
            b"ok"
        );
        server.await??;
        Ok(())
    }

    #[test]
    fn shared_pool_and_signed_log_boundaries() -> Result<(), Box<dyn std::error::Error>> {
        assert!(Arc::ptr_eq(
            &GitHubClient::shared()?,
            &GitHubClient::shared()?
        ));
        assert!(is_actions_blob(&reqwest::Url::parse(
            "https://x.blob.core.windows.net/log"
        )?));
        for bad in [
            "http://x.blob.core.windows.net/log",
            "https://x.blob.core.windows.net.invalid/",
            "https://a@x.actions.githubusercontent.com/",
            "https://x.actions.githubusercontent.com:444/",
        ] {
            assert!(!is_actions_blob(&reqwest::Url::parse(bad)?));
        }
        Ok(())
    }

    #[tokio::test]
    async fn observed_quota_blocks_sibling_session_but_not_other_resources()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let session = GitHubSession::loopback(listener.local_addr()?)?;
        let peer = GitHubSession {
            client: session.client.clone(),
            credential: session.credential.clone(),
            base: session.base.clone(),
        };
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            let mut lines = BufReader::new(&mut stream).lines();
            while let Some(line) = lines.next_line().await? {
                if line.is_empty() {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nX-RateLimit-Resource: core\r\nX-RateLimit-Limit: 100\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 4102444800\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await
        });
        session
            .request(Method::GET, "a/b", "user", None, "json", false)
            .await?;
        server.await??;
        assert!(matches!(
            peer.request(Method::GET, "c/d", "issues", None, "json", false)
                .await,
            Err(ScmError::RateLimited { .. })
        ));
        let scope = credential_fingerprint("github.com", &peer.credential.token);
        peer.client
            .quota
            .admit("github.com", "graphql", &scope, false, now_epoch_ms())?;
        Ok(())
    }
}
