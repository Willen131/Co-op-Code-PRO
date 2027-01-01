//! Only recognized remotes select credentials. Never use caller-provided hosts as API bases.
use super::*;
use coop_scm::{PullRequestSummary as Pull, RemoteRepositoryRef as Repo, *};

pub(crate) fn recognize(url: &str) -> Option<Repo> {
    let drivers: [&dyn ForgeDriver; 7] = [
        &github::GitHubForgeDriver,
        &gitlab::GitLabForgeDriver,
        &bitbucket::BitbucketForgeDriver,
        &azure::AzureDevOpsForgeDriver,
        &gitcafe::GitCafeForgeDriver,
        &forgejo::ForgejoForgeDriver,
        &cursor_origin::CursorOriginForgeDriver,
    ];
    let repo = drivers
        .iter()
        .find_map(|driver| driver.recognize_remote(url))?;
    if repo.owner.split('/').chain([repo.repo.as_str()]).any(|s| {
        matches!(s, "" | "." | "..")
            || s.contains(['?', '#', '\\', '%'])
            || s.chars().any(char::is_control)
    }) {
        return None;
    }
    Some(repo)
}

fn token(key: &str) -> Result<String> {
    std::env::var(key)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(unavailable)
}

fn github_client() -> Result<Arc<github::GitHubClient>> {
    github::GitHubClient::shared().map_err(|_| unavailable())
}

fn gitlab_client(repo: &Repo) -> Result<gitlab::GitLabClient> {
    let host = std::env::var("GITLAB_HOST").unwrap_or_else(|_| "gitlab.com".into());
    if repo.host != host {
        return Err(invalid());
    }
    gitlab::GitLabClient::new(
        &host,
        gitlab::GitLabAuth::PrivateToken(token("GITLAB_TOKEN")?),
        Duration::from_secs(15),
    )
    .map_err(|_| unavailable())
}

fn forgejo_client(repo: &Repo) -> Result<forgejo::ForgejoClient> {
    let host = std::env::var("FORGEJO_HOST").unwrap_or_else(|_| "codeberg.org".into());
    let auth = (host == repo.host)
        .then(|| token("FORGEJO_TOKEN").ok())
        .flatten();
    forgejo::ForgejoClient::new(format!("https://{}", repo.host), auth).map_err(|_| unavailable())
}

fn cafe_token(repo: &Repo) -> Result<String> {
    gitcafe::environment_token(
        &repo.host,
        std::env::var("CAFE_HOST").ok().as_deref(),
        std::env::var("CAFE_TOKEN").ok().as_deref(),
    )
    .ok_or_else(unavailable)
}

fn cursor() -> Result<cursor_origin::CursorOriginClient> {
    cursor_origin::CursorOriginClient::new(
        Arc::new(cursor_origin::OriginTokenCache::new()),
        Arc::new(SourceControlRateLimit::new()),
    )
    .map_err(|_| unavailable())
}

pub(crate) async fn pulls(repo: &Repo) -> Result<Vec<Pull>> {
    let path = format!("{}/{}", repo.owner, repo.repo);
    let fail = |_| unavailable();
    match repo.forge_kind.as_str() {
        "github" if repo.host == "github.com" => {
            github_client()?
                .list_pull_requests(repo, "all", false)
                .await
        }
        "gitlab" => gitlab_client(repo)?.list_merge_requests(&path, "all").await,
        "bitbucket" => {
            bitbucket::BitbucketClient::new(None, bitbucket::resolve_credential_from_env(None))
                .map_err(fail)?
                .list_pull_requests(&repo.owner, &repo.repo, "OPEN", 100)
                .await
        }
        "azure-devops" => {
            azure::AzureRestClient::new(&token("AZURE_DEVOPS_EXT_PAT")?)
                .map_err(fail)?
                .list_pull_requests(repo, Some("all"))
                .await
        }
        "gitcafe" => {
            gitcafe::GitCafeClient::new(&repo.host, Duration::from_secs(15))
                .map_err(fail)?
                .list_pulls(repo, &cafe_token(repo)?)
                .await
        }
        "forgejo" => {
            let data = forgejo_client(repo)?
                .fetch_json(Method::GET, &format!("repos/{path}/pulls?state=all"), None)
                .await
                .map_err(fail)?;
            rows(&data)?
                .iter()
                .map(forgejo::parse_pull_request_json)
                .collect()
        }
        "cursor-origin" => cursor()?.list_pull_requests(repo, false).await,
        _ => return Err(unavailable()),
    }
    .map_err(fail)
}

pub(crate) async fn create(repo: &Repo, request: &PullRequestCreateRequest) -> Result<Pull> {
    let path = format!("{}/{}", repo.owner, repo.repo);
    let fail = |_| unavailable();
    match repo.forge_kind.as_str() {
        "github" if repo.host == "github.com" => {
            github_client()?.create_pull_request(repo, request).await
        }
        "gitlab" => {
            gitlab_client(repo)?
                .create_merge_request(&path, request)
                .await
        }
        "bitbucket" => {
            bitbucket::BitbucketClient::new(None, bitbucket::resolve_credential_from_env(None))
                .map_err(fail)?
                .create_pull_request(&repo.owner, &repo.repo, request)
                .await
        }
        "gitcafe" => gitcafe::GitCafeClient::new(&repo.host, Duration::from_secs(15))
            .map_err(fail)?
            .create_pull(repo, request, &cafe_token(repo)?)
            .await
            .map(|p| p.summary),
        "forgejo" => {
            let body = json!({"head":request.head_branch,"base":request.base_branch,
                "title":request.title,"body":request.body});
            let data = forgejo_client(repo)?
                .fetch_json(Method::POST, &format!("repos/{path}/pulls"), Some(&body))
                .await
                .map_err(fail)?;
            forgejo::parse_pull_request_json(&data)
        }
        "azure-devops" => return azure_create(repo, request).await,
        "cursor-origin" => cursor()?.create_pull_request(repo, request).await,
        _ => return Err(unavailable()),
    }
    .map_err(fail)
}

async fn azure_create(repo: &Repo, request: &PullRequestCreateRequest) -> Result<Pull> {
    let project = repo.project.as_deref().ok_or_else(invalid)?;
    let mut url = reqwest::Url::parse("https://dev.azure.com").map_err(|_| invalid())?;
    url.path_segments_mut().map_err(|_| invalid())?.extend([
        repo.owner.as_str(),
        project,
        "_apis",
        "git",
        "repositories",
        &repo.repo,
        "pullrequests",
    ]);
    url.query_pairs_mut()
        .append_pair("api-version", azure::AZURE_REST_API_VERSION);
    let client = Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| unavailable())?;
    let auth =
        azure::azure_pat_auth_header(&token("AZURE_DEVOPS_EXT_PAT")?).map_err(|_| unavailable())?;
    let mut response = client
        .post(url)
        .header("Authorization", auth)
        .json(
            &json!({"sourceRefName":format!("refs/heads/{}",request.head_branch),
            "targetRefName":format!("refs/heads/{}",request.base_branch),
            "title":request.title,"description":request.body,"isDraft":request.draft}),
        )
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|_| unavailable())?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
        if bytes.len() + chunk.len() > GITHUB_MAX_RESPONSE_BYTES {
            return Err(unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    azure::parse_pr_json(std::str::from_utf8(&bytes).map_err(|_| unavailable())?)
        .map_err(|_| unavailable())
}

pub(crate) fn state(pull: &Pull) -> &'static str {
    match pull.state {
        PullRequestState::Open | PullRequestState::Draft => "open",
        PullRequestState::Closed => "closed",
        PullRequestState::Merged => "merged",
    }
}

pub(super) fn entry(project: &listing::Project, repo: &Repo, pull: &Pull) -> Value {
    let author = pull.author.as_ref().map(|login| {
        json!({"login":login,"name":null,
        "avatarUrl":null,"isBot":false})
    });
    json!({"provider":repo.forge_kind,"host":repo.host,"projectId":project.id,
        "projectTitle":project.title,"repository":format!("{}/{}",repo.owner,repo.repo),
        "number":pull.number,"title":pull.title,"url":pull.web_url,"state":state(pull),
        "isDraft":pull.state==PullRequestState::Draft,"headBranch":pull.head_branch,
        "baseBranch":pull.base_branch,"headSha":pull.head_sha,"author":author,"closedAt":null,
        "mergedAt":null,"createdAt":"1970-01-01T00:00:00Z","updatedAt":"1970-01-01T00:00:00Z","labels":[],
        "viewerReviewRequested":false,"mergeability":"unknown","additions":0,"deletions":0})
}

pub(super) async fn read(
    project: &listing::Project,
    repo: &Repo,
    method: &str,
    p: &Value,
) -> Output {
    let path = format!("{}/{}", repo.owner, repo.repo);
    if !required(p, "repository")?.eq_ignore_ascii_case(&path)
        || optional(p, "host")?.is_some_and(|host| !host.eq_ignore_ascii_case(&repo.host))
        || p.get("expectedAccountId").is_some()
    {
        return Err(invalid());
    }
    let n = number(p, false)?;
    let fail = |_| unavailable();
    let pull = match repo.forge_kind.as_str() {
        "gitlab" => gitlab_client(repo)?.get_merge_request(&path, n).await,
        "bitbucket" => {
            bitbucket::BitbucketClient::new(None, bitbucket::resolve_credential_from_env(None))
                .map_err(fail)?
                .get_pull_request(&repo.owner, &repo.repo, n)
                .await
        }
        "azure-devops" => {
            azure::AzureRestClient::new(&token("AZURE_DEVOPS_EXT_PAT")?)
                .map_err(fail)?
                .get_pull_request(repo, n)
                .await
        }
        "gitcafe" => gitcafe::GitCafeClient::new(&repo.host, Duration::from_secs(15))
            .map_err(fail)?
            .get_pull(repo, n, &cafe_token(repo)?)
            .await
            .map(|v| v.summary),
        "forgejo" => {
            let data = forgejo_client(repo)?
                .fetch_json(Method::GET, &format!("repos/{path}/pulls/{n}"), None)
                .await
                .map_err(fail)?;
            forgejo::parse_pull_request_json(&data)
        }
        _ => Ok(pulls(repo)
            .await?
            .into_iter()
            .find(|pr| pr.number == n)
            .ok_or_else(unavailable)?),
    }
    .map_err(fail)?;
    if pull.number != n {
        return Err(unavailable());
    }
    let mut row = entry(project, repo, &pull);
    let checks = pull
        .checks
        .iter()
        .map(|check| {
            let status = match check.conclusion.as_deref().unwrap_or(&check.status) {
                "success" | "passed" => "success",
                "failure" | "failed" | "timed_out" => "failure",
                "cancelled" | "canceled" => "cancelled",
                "skipped" => "skipped",
                "neutral" => "neutral",
                "action_required" => "action-required",
                _ => "pending",
            };
            json!({"name":check.name,"status":status,"description":null,
            "required":check.required,"url":check.details_url})
        })
        .collect::<Vec<_>>();
    if method == "pullRequests.checks" {
        return Ok(json!({"state":state(&pull),"checks":checks}));
    }
    if method == "pullRequests.detail" {
        row["workspaceRoot"] = json!(project.root);
        row["body"] = json!(pull.body);
        row["changedFiles"] = json!(0);
        row["reviewers"] = json!([]);
        row["checks"] = json!(checks);
        row["mergeCapabilities"] = json!({"merge":false,"squash":false,"rebase":false});
        row["capabilities"] = json!({"diff":false,"comment":false,"actions":[],"mergeMethods":[],
            "search":false,"review":{"inlineComment":false,"rangeComment":false,"reply":false,
            "resolve":false,"verdicts":[]},"reviewers":{"request":false,"listCandidates":false}});
        row["viewerPermissions"] = json!({"actions":[],"comment":false,"resolve":false,
            "verdicts":[],"requestReviewers":false,"labels":false,"editChangeRequest":false});
    }
    Ok(row)
}
