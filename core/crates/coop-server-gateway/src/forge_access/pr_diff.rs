use super::{Client, GatewayError, Output, Result, Value, json};
use coop_scm::{azure, bitbucket, forgejo, gitlab};
use coop_sqlite::SqliteKernel;
use reqwest::{
    Url,
    header::{AUTHORIZATION, HeaderMap, LOCATION},
};
use std::time::Duration;

mod azure_diff;
mod patch;
#[cfg(test)]
mod tests;

fn invalid() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Invalid or inconsistent pull request diff request".into(),
    }
}
fn unavailable() -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: "Pull request diff unavailable for this project or account".into(),
    }
}

fn string<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p[k].as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(invalid)
}
fn optional<'a>(p: &'a Value, k: &str) -> Result<Option<&'a str>> {
    p.get(k).map(|_| string(p, k)).transpose()
}
fn sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn safe_path(path: &str) -> bool {
    !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|s| !matches!(s, "" | "." | ".."))
}

pub(crate) async fn pull_diff(db: &SqliteKernel, p: &Value) -> Output {
    if p["host"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("github.com"))
    {
        return crate::forge_rpc::pull_diff(db, p).await;
    }
    let id = string(p, "projectId")?;
    let root: String = db
        .read(|db| {
            Ok(db.query_row(
                "SELECT workspace_root FROM projection_projects
             WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",
                [id],
                |r| r.get(0),
            )?)
        })
        .map_err(|_| invalid())?;
    let root = std::path::Path::new(&root);
    if !root.is_absolute() || !root.join(".git").exists() {
        return Err(unavailable());
    }
    let mut git = coop_process_guard::silent_tokio_command("git");
    git.arg("-C")
        .arg(root)
        .args(["remote", "get-url", "origin"])
        .kill_on_drop(true);
    for k in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_CONFIG_COUNT",
    ] {
        git.env_remove(k);
    }
    let out = tokio::time::timeout(Duration::from_secs(5), git.output())
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    if !out.status.success() {
        return Err(unavailable());
    }
    let origin = std::str::from_utf8(&out.stdout)
        .map_err(|_| invalid())?
        .trim();
    if coop_scm::parse_remote_host_and_path(origin).is_some_and(|(host, _)| host == "github.com") {
        return crate::forge_rpc::pull_diff(db, p).await;
    }
    let diff = Diff::bind(origin, p)?;
    let client = diff.client()?;
    tokio::time::timeout(Duration::from_secs(45), diff.read(&client))
        .await
        .map_err(|_| unavailable())?
}

#[derive(PartialEq)]
enum Forge {
    GitLab,
    Bitbucket,
    Forgejo,
    Azure,
}
struct Diff<'a> {
    forge: Forge,
    base: Url,
    number: u64,
    commit: Option<&'a str>,
    cursor: Option<&'a str>,
    path: Option<&'a str>,
}

fn configured_host(key: &str, fallback: &str) -> String {
    let value = std::env::var(key).unwrap_or_default();
    let raw = value.trim().trim_end_matches('/');
    let host = raw.strip_prefix("https://").unwrap_or(raw);
    if host.is_empty()
        || !host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
    {
        return fallback.into();
    }
    host.to_ascii_lowercase()
}

impl<'a> Diff<'a> {
    fn bind(origin: &str, p: &'a Value) -> Result<Self> {
        let number = p["number"]
            .as_u64()
            .filter(|n| (1..=i32::MAX as u64).contains(n))
            .ok_or_else(invalid)?;
        let repository = string(p, "repository")?;
        let host = optional(p, "host")?;
        let commit = optional(p, "commit")?;
        let path = optional(p, "path")?;
        let cursor = optional(p, "cursor")?.filter(|_| path.is_none());
        // Only GitHub can pin a verified routing identity.
        if p.get("expectedAccountId").is_some()
            || p.get("allowStale").is_some_and(|v| !v.is_boolean())
            || commit.is_some_and(|v| !sha(v))
            || path.is_some_and(|v| !safe_path(v))
        {
            return Err(invalid());
        }
        let (remote, repo) =
            coop_scm::parse_remote_host_and_path(origin).ok_or_else(unavailable)?;
        if origin.contains("://") {
            let url = Url::parse(origin).map_err(|_| invalid())?;
            if url
                .host_str()
                .is_none_or(|h| !h.eq_ignore_ascii_case(&remote))
                || url
                    .port()
                    .is_some_and(|port| url.scheme() != "ssh" || port != 22)
            {
                return Err(invalid());
            }
        }
        let (forge, base) = if let Some(azure) = azure::parse_azure_remote(origin) {
            let components = repo.split('/').count();
            let expected = if remote.ends_with(".visualstudio.com")
                && remote != "vs-ssh.visualstudio.com"
                && !repo.to_ascii_lowercase().starts_with("defaultcollection/")
            {
                3
            } else {
                4
            };
            if components != expected {
                return Err(invalid());
            }
            (Forge::Azure, azure_diff::base(&azure, host, repository)?)
        } else {
            if host.is_some_and(|v| !v.eq_ignore_ascii_case(&remote))
                || !repository.eq_ignore_ascii_case(&repo)
                || !safe_path(&repo)
                || !repo
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_./~".contains(&b))
                || (remote != "gitlab.com"
                    && remote != configured_host("GITLAB_HOST", "gitlab.com")
                    && repo.split('/').count() != 2)
            {
                return Err(invalid());
            }
            let (forge, root) = match remote.as_str() {
                name if name == "gitlab.com"
                    || name == configured_host("GITLAB_HOST", "gitlab.com") =>
                {
                    if cursor.is_some_and(|v| {
                        v.len() > 7 || v.starts_with('0') || !v.bytes().all(|b| b.is_ascii_digit())
                    }) {
                        return Err(invalid());
                    }
                    (
                        Forge::GitLab,
                        format!(
                            "https://{name}/api/v4/projects/{}/",
                            gitlab::encode_project_path(&repo)
                        ),
                    )
                }
                "bitbucket.org" => (
                    Forge::Bitbucket,
                    format!("{}/repositories/{repo}/", bitbucket::DEFAULT_API_BASE_URL),
                ),
                name if forgejo::FORGEJO_DEFAULT_HOSTS.contains(&name)
                    || name == configured_host("FORGEJO_HOST", "")
                    || name == configured_host("GITEA_HOST", "gitea.com") =>
                {
                    (
                        Forge::Forgejo,
                        format!("https://{name}/api/v1/repos/{repo}/"),
                    )
                }
                _ => return Err(unavailable()),
            };
            (forge, Url::parse(&root).map_err(|_| invalid())?)
        };
        if (matches!(forge, Forge::Bitbucket | Forge::Forgejo) && cursor.is_some())
            || (forge == Forge::GitLab && commit.is_some() && path.is_some())
        {
            return Err(invalid());
        }
        Ok(Self {
            forge,
            base,
            number,
            commit,
            cursor,
            path,
        })
    }

    fn client(&self) -> Result<Client> {
        let token = |key: &str| std::env::var(key).ok().filter(|s| !s.trim().is_empty());
        let mut headers = HeaderMap::new();
        let auth = match self.forge {
            Forge::GitLab => {
                if self.base.host_str()
                    == Some(configured_host("GITLAB_HOST", "gitlab.com").as_str())
                    && let Some(value) =
                        token("GITLAB_TOKEN").or_else(|| token("GITLAB_ACCESS_TOKEN"))
                {
                    gitlab::GitLabAuth::PrivateToken(value)
                        .apply_headers(&mut headers)
                        .map_err(|_| unavailable())?;
                }
                None
            }
            Forge::Bitbucket => bitbucket::resolve_credential_from_env(None)
                .map(|c| bitbucket::authorization_header(&c)),
            Forge::Forgejo => token(match self.base.host_str() {
                Some(host) if host == configured_host("GITEA_HOST", "gitea.com") => "GITEA_TOKEN",
                Some(host) if host == configured_host("FORGEJO_HOST", "forgejo.org") => {
                    "FORGEJO_TOKEN"
                }
                Some("codeberg.org") => "CODEBERG_TOKEN",
                Some("forgejo.org" | "gitea.com") => return Err(unavailable()),
                _ => return Err(invalid()),
            })
            .map(|s| format!("token {s}")),
            Forge::Azure => token("AZURE_DEVOPS_EXT_PAT")
                .map(|s| azure::azure_pat_auth_header(&s))
                .transpose()
                .map_err(|_| unavailable())?,
        };
        if let Some(value) = auth {
            headers.insert(AUTHORIZATION, value.parse().map_err(|_| unavailable())?);
        }
        for value in headers.values_mut() {
            value.set_sensitive(true)
        }
        Client::builder()
            .user_agent("Co-op-Code")
            .https_only(true)
            .default_headers(headers)
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| unavailable())
    }

    async fn get(&self, client: &Client, path: &str, limit: usize) -> Result<Vec<u8>> {
        self.get_optional(client, path, limit)
            .await?
            .ok_or_else(unavailable)
    }

    async fn get_optional(
        &self,
        client: &Client,
        path: &str,
        limit: usize,
    ) -> Result<Option<Vec<u8>>> {
        let mut url = self.base.join(path).map_err(|_| invalid())?;
        for _ in 0..=bitbucket::MAX_REDIRECTS {
            if url.origin() != self.base.origin()
                || !url.path().starts_with(self.base.path())
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err(unavailable());
            }
            let mut response = client
                .get(url.clone())
                .send()
                .await
                .map_err(|_| unavailable())?;
            if self.forge == Forge::Bitbucket && response.status().is_redirection() {
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(unavailable)?;
                url = url.join(location).map_err(|_| unavailable())?;
                continue;
            }
            if response.status() == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if !response.status().is_success() {
                return Err(unavailable());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
                if bytes.len() + chunk.len() > limit {
                    return Err(unavailable());
                }
                bytes.extend_from_slice(&chunk);
            }
            return Ok(Some(bytes));
        }
        Err(unavailable())
    }

    async fn json(&self, client: &Client, path: &str) -> Output {
        let bytes = self
            .get(client, path, bitbucket::MAX_RESPONSE_BYTES)
            .await?;
        serde_json::from_slice(&bytes).map_err(|_| unavailable())
    }

    async fn verify_commit(&self, client: &Client, commit: &str) -> Result<()> {
        let n = self.number;
        for page in 1..=3 {
            let (path, key, size) = match self.forge {
                Forge::GitLab => (
                    format!("merge_requests/{n}/commits?per_page=100&page={page}"),
                    "id",
                    100,
                ),
                Forge::Bitbucket => (
                    format!("pullrequests/{n}/commits?pagelen=50&page={page}"),
                    "hash",
                    50,
                ),
                Forge::Forgejo => (format!("pulls/{n}/commits?limit=50&page={page}"), "sha", 50),
                Forge::Azure => (
                    format!(
                        "pullRequests/{n}/commits?$top=100&$skip={}&api-version={}",
                        (page - 1) * 100,
                        azure::AZURE_REST_API_VERSION
                    ),
                    "commitId",
                    100,
                ),
            };
            let data = self.json(client, &path).await?;
            let rows = data
                .get(if self.forge == Forge::Azure {
                    "value"
                } else {
                    "values"
                })
                .unwrap_or(&data)
                .as_array()
                .ok_or_else(unavailable)?;
            if rows.iter().any(|v| v[key] == commit) {
                return Ok(());
            }
            if rows.len() < size {
                break;
            }
        }
        Err(invalid())
    }

    async fn read(&self, client: &Client) -> Output {
        if let Some(commit) = self.commit {
            self.verify_commit(client, commit).await?
        }
        let n = self.number;
        let path = match (&self.forge, self.commit) {
            (Forge::GitLab, None) if self.path.is_some() => format!("merge_requests/{n}/raw_diffs"),
            (Forge::GitLab, _) => return self.gitlab_page(client).await,
            (Forge::Bitbucket, None) => format!("pullrequests/{n}/diff"),
            (Forge::Bitbucket, Some(sha)) => format!("diff/{sha}"),
            (Forge::Forgejo, None) => format!("pulls/{n}.diff"),
            (Forge::Forgejo, Some(sha)) => format!("git/commits/{sha}.diff"),
            (Forge::Azure, _) => return self.azure_page(client).await,
        };
        let limit = if self.forge == Forge::Bitbucket {
            bitbucket::MAX_RESPONSE_BYTES
        } else {
            forgejo::FORGEJO_MAX_OUTPUT_BYTES
        };
        let raw = self.get(client, &path, limit).await?;
        patch::raw(
            std::str::from_utf8(&raw).map_err(|_| unavailable())?,
            self.path,
            self.cursor,
        )
    }
}
