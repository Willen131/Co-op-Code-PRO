//! GitHub RPCs resolve the target from the stored project before using any credentials.
use crate::{AuthenticatedSession, GatewayError, ws_rpc::WsRpcOutcome};
use coop_contracts::generated::ws_methods::client_guarded_rpc_scope;
use coop_scm::{
    ForgeDriver,
    github::{
        GITHUB_API_VERSION, GITHUB_MAX_RESPONSE_BYTES, GitHubCredentialResolver, GitHubForgeDriver,
    },
};
use coop_sqlite::SqliteKernel;
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

mod activity;
mod detail;
mod diff;
mod guides;
mod listing;
mod reads;
mod stats;
mod subscriptions;
#[cfg(test)]
mod tests;
mod writes;

type Result<T> = std::result::Result<T, GatewayError>;
type Output = Result<Value>;

pub(crate) struct Refreshes {
    revision: tokio::sync::watch::Sender<u64>,
    reported: parking_lot::Mutex<std::collections::VecDeque<(String, Value, std::time::Instant)>>,
    guides: Arc<parking_lot::Mutex<std::collections::HashMap<String, Value>>>,
}

impl Default for Refreshes {
    fn default() -> Self {
        Self {
            revision: tokio::sync::watch::channel(0).0,
            reported: Default::default(),
            guides: Default::default(),
        }
    }
}

impl Refreshes {
    fn bump(&self) {
        self.revision.send_modify(|v| *v = v.saturating_add(1));
    }
    fn report(&self, key: String, state: Value) {
        let mut prior = self.reported.lock();
        if let Some(pos) = prior.iter().position(|v| v.0 == key) {
            if prior[pos].1 == state && prior[pos].2.elapsed() < Duration::from_secs(300) {
                return;
            }
            prior.remove(pos);
        }
        if prior.len() >= 2048 {
            prior.pop_front();
        }
        prior.push_back((key, state, std::time::Instant::now()));
        self.bump();
    }
}

fn invalid() -> GatewayError {
    GatewayError::BadRequest {
        reason: "Invalid or inconsistent repository request".into(),
    }
}
fn unavailable() -> GatewayError {
    GatewayError::ServiceUnavailable {
        reason: "GitHub operation unavailable for this project or account".into(),
    }
}
fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(invalid)
}
fn optional<'a>(v: &'a Value, k: &str) -> Result<Option<&'a str>> {
    v.get(k).map(|_| required(v, k)).transpose()
}
fn rows(v: &Value) -> Result<&[Value]> {
    v.as_array().map(Vec::as_slice).ok_or_else(unavailable)
}
fn positive(n: u64) -> Result<u64> {
    if (1..=i32::MAX as u64).contains(&n) {
        Ok(n)
    } else {
        Err(invalid())
    }
}
fn numeric(raw: &str) -> Result<u64> {
    let n = positive(raw.parse().map_err(|_| invalid())?)?;
    if n.to_string() != raw {
        return Err(invalid());
    }
    Ok(n)
}
fn number(p: &Value, issue: bool) -> Result<u64> {
    if issue {
        numeric(required(p, "key")?)
    } else {
        positive(p["number"].as_u64().ok_or_else(invalid)?)
    }
}

pub(crate) fn supports(method: &str) -> bool {
    matches!(
        method,
        "pullRequests.linkedThreads"
            | "pullRequests.list"
            | "pullRequests.stack"
            | "pullRequests.generateReviewGuide"
            | "pullRequests.reviewGuide"
            | "pullRequests.filterOptions"
            | "pullRequests.changeBreakdown"
            | "pullRequests.reportState"
            | "issues.list"
            | "pullRequests.detail"
            | "issues.detail"
            | "pullRequests.activity"
            | "pullRequests.threadComments"
            | "pullRequests.routing"
            | "pullRequests.routingIdentity"
            | "pullRequests.invalidate"
            | "pullRequests.subscribeRefreshes"
            | "pullRequests.subscribeLinkedThreadRefreshes"
            | "pullRequests.checks"
            | "pullRequests.filesViewed"
            | "pullRequests.setFilesViewed"
            | "pullRequests.setReaction"
            | "issues.react"
            | "pullRequests.diffFileContents"
            | "issues.linkedThreads"
            | "pullRequests.summary"
            | "pullRequests.preview"
            | "pullRequests.labelCandidates"
            | "pullRequests.reviewerCandidates"
            | "issues.candidates"
            | "issues.comments"
            | "pullRequests.comment"
            | "issues.comment"
            | "pullRequests.update"
            | "issues.update"
            | "issues.setState"
            | "pullRequests.requestReviewers"
            | "pullRequests.setLabels"
            | "pullRequests.runAction"
            | "pullRequests.submitReview"
            | "pullRequests.replyToThread"
            | "pullRequests.setThreadResolution"
            | "pullRequests.updateComment"
    )
}

fn authorize(method: &str, session: &AuthenticatedSession) -> Result<()> {
    let scope = client_guarded_rpc_scope(method).unwrap_or("orchestration:read");
    if session.is_mcp_client || !session.has_scope(scope) {
        return Err(GatewayError::Forbidden {
            reason: format!("{method} requires {scope}"),
        });
    }
    Ok(())
}

fn validate(payload: &Value, repo: &str, issue: bool) -> Result<()> {
    if !required(payload, if issue { "scope" } else { "repository" })?.eq_ignore_ascii_case(repo)
        || optional(payload, "host")?.is_some_and(|s| !s.eq_ignore_ascii_case("github.com"))
        || (issue && payload["tracker"] != "github")
        || payload
            .get("expectedAccountId")
            .is_some_and(|v| v.as_str().is_none_or(|s| s.is_empty()))
        || payload.get("allowStale").is_some_and(|v| !v.is_boolean())
    {
        return Err(invalid());
    }
    Ok(())
}

async fn repository(db: &SqliteKernel, p: &Value, issue: bool) -> Result<String> {
    let id = required(p, "projectId")?;
    let root:String=db.read(|db|Ok(db.query_row("SELECT workspace_root FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL",[id],|r|r.get(0))?)).map_err(|_|invalid())?;
    let repo = origin(&root).await?;
    validate(p, &repo, issue)?;
    Ok(repo)
}

async fn origin(root: &str) -> Result<String> {
    let path = std::path::Path::new(root);
    if !path.is_absolute() || !path.join(".git").exists() {
        return Err(unavailable());
    }
    let mut git = coop_process_guard::silent_tokio_command("git");
    git.arg("-C")
        .arg(path)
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
    let remote = GitHubForgeDriver
        .recognize_remote(
            std::str::from_utf8(&out.stdout)
                .map_err(|_| invalid())?
                .trim(),
        )
        .filter(|v| v.host == "github.com")
        .ok_or_else(unavailable)?;
    let repo = format!("{}/{}", remote.owner, remote.repo).to_ascii_lowercase();
    Ok(repo)
}

struct Api {
    client: Client,
    token: String,
    repo: String,
    base: String,
}

impl Api {
    async fn identity(&self) -> Output {
        let user = self.get("user").await?;
        Ok(
            json!({"viewer":required(&user,"login")?,"accountId":user["id"].as_u64().ok_or_else(unavailable)?.to_string(),
            "host":"github.com","provider":"github"}),
        )
    }
    async fn verify_account(&self, p: &Value) -> Result<()> {
        if let Some(expected) = optional(p, "expectedAccountId")?
            && self.identity().await?["accountId"] != expected
        {
            return Err(invalid());
        }
        Ok(())
    }
    async fn open(repo: String) -> Result<Self> {
        let token = GitHubCredentialResolver::new()
            .resolve("github.com", None, None)
            .await
            .map_err(|_| unavailable())?
            .token;
        let client = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .user_agent("Co-op-Code")
            .build()
            .map_err(|_| unavailable())?;
        Ok(Self {
            client,
            token,
            repo,
            base: "https://api.github.com".into(),
        })
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        accept: &str,
    ) -> Result<Vec<u8>> {
        let url = if matches!(path, "graphql" | "user") {
            format!("{}/{path}", self.base)
        } else if path.is_empty() {
            format!("{}/repos/{}", self.base, self.repo)
        } else {
            format!("{}/repos/{}/{}", self.base, self.repo, path)
        };
        let mut req = self
            .client
            .request(method, url)
            .bearer_auth(&self.token)
            .header("X-GitHub-Api-Version", GITHUB_API_VERSION)
            .header("Accept", accept);
        if let Some(data) = body {
            req = req.json(data);
        }
        let mut response = req.send().await.map_err(|_| unavailable())?;
        if !response.status().is_success() {
            return Err(unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if bytes.len() + chunk.len() > GITHUB_MAX_RESPONSE_BYTES {
                return Err(unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    async fn json(&self, method: Method, path: &str, body: Option<&Value>) -> Output {
        let bytes = self
            .request(method, path, body, "application/vnd.github+json")
            .await?;
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|_| unavailable())
    }
    async fn get(&self, path: &str) -> Output {
        self.json(Method::GET, path, None).await
    }
    async fn item(&self, n: u64, issue: bool) -> Output {
        let resource = if issue { "issues" } else { "pulls" };
        let result = self.get(&format!("{resource}/{n}")).await?;
        let kind = if issue { "issues" } else { "pull" };
        if result["number"] != n
            || (issue && result.get("pull_request").is_some())
            || !required(&result, "html_url")?
                .eq_ignore_ascii_case(&format!("https://github.com/{}/{kind}/{n}", self.repo))
        {
            return Err(unavailable());
        }
        Ok(result)
    }
}

pub(crate) async fn dispatch(
    method: &str,
    p: Value,
    session: &AuthenticatedSession,
    shell: Arc<crate::ws_rpc_shell_store::ShellStore>,
    refresh: &Refreshes,
) -> Result<WsRpcOutcome> {
    authorize(method, session)?;
    let db = shell.sqlite();
    match method {
        "pullRequests.subscribeRefreshes" => return Ok(subscriptions::refresh(&refresh.revision)),
        "pullRequests.filterOptions" => {
            return stats::filters(db, &p).await.map(WsRpcOutcome::Unary);
        }
        "pullRequests.reportState" => {
            let reference = &p["reference"];
            let n = number(reference, false)?;
            if !matches!(p["state"].as_str(), Some("open" | "closed" | "merged"))
                || p.get("isDraft").is_some_and(|v| !v.is_boolean())
            {
                return Err(invalid());
            }
            let repo = repository(db, reference, false).await?;
            refresh.report(format!("{repo}#{n}"), json!([p["state"], p["isDraft"]]));
            return Ok(WsRpcOutcome::UnaryVoid);
        }
        "pullRequests.subscribeLinkedThreadRefreshes" => return Ok(subscriptions::linked(&shell)),
        "pullRequests.invalidate" => {
            if p.get("filesViewedOnly").is_some_and(|v| !v.is_boolean()) {
                return Err(invalid());
            }
            if let Some(reference) = p.get("reference") {
                number(reference, false)?;
                repository(db, reference, false).await?;
            }
            refresh.bump();
            return Ok(WsRpcOutcome::UnaryVoid);
        }
        "pullRequests.routingIdentity" => {
            if !required(&p, "host")?.eq_ignore_ascii_case("github.com") {
                return Err(invalid());
            }
            for project in listing::projects(db, &p)? {
                if let Ok(repo) = origin(&project.root).await {
                    return Api::open(repo)
                        .await?
                        .identity()
                        .await
                        .map(WsRpcOutcome::Unary);
                }
            }
            return Err(unavailable());
        }
        "pullRequests.list" | "issues.list" => {
            return listing::list(db, &p, method == "issues.list")
                .await
                .map(WsRpcOutcome::Unary);
        }
        _ => {}
    }
    if matches!(
        method,
        "issues.linkedThreads" | "pullRequests.linkedThreads"
    ) {
        return reads::linked(db, &p, method == "issues.linkedThreads").map(WsRpcOutcome::Unary);
    }
    let issue = method.starts_with("issues.");
    let repo = repository(db, &p, issue).await?;
    let n = if method == "issues.candidates" {
        None
    } else {
        Some(number(&p, issue)?)
    };
    let api = Api::open(repo).await?;
    api.verify_account(&p).await?;
    if method == "pullRequests.routing" {
        let project = listing::projects(db, &p)?
            .into_iter()
            .next()
            .ok_or_else(invalid)?;
        let mut result = api.identity().await?;
        result["projectTitle"] = json!(project.title);
        result["workspaceRoot"] = json!(project.root);
        return Ok(WsRpcOutcome::Unary(result));
    }
    let Some(n) = n else {
        return reads::candidates(&api, &p, None, method)
            .await
            .map(WsRpcOutcome::Unary);
    };
    let item = api.item(n, issue).await?;
    if matches!(
        method,
        "pullRequests.generateReviewGuide" | "pullRequests.reviewGuide"
    ) {
        return guides::read_or_start(
            api,
            &shell,
            refresh,
            n,
            &item,
            method == "pullRequests.generateReviewGuide",
        )
        .await
        .map(WsRpcOutcome::Unary);
    }
    let output = if client_guarded_rpc_scope(method).is_some() {
        if repository(db, &p, issue).await? != api.repo {
            return Err(invalid());
        }
        let value = writes::execute(&api, method, &p, n, &item).await?;
        if !issue {
            refresh.bump();
        }
        if value.is_null() {
            return Ok(WsRpcOutcome::UnaryVoid);
        }
        value
    } else if matches!(method, "pullRequests.detail" | "issues.detail") {
        detail::get(db, &api, &p, &item, issue).await?
    } else {
        reads::execute(&api, method, &p, n, &item).await?
    };
    Ok(WsRpcOutcome::Unary(output))
}

pub(crate) async fn pull_diff(db: &SqliteKernel, p: &Value) -> Output {
    let n = number(p, false)?;
    let repo = repository(db, p, false).await?;
    let api = Api::open(repo).await?;
    api.verify_account(p).await?;
    diff::read(&api, n, p).await
}
