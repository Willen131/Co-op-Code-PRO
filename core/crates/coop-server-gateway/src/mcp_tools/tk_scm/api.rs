use super::*;
use coop_scm::github::GitHubSession;
use reqwest::Method;

pub(super) struct Api<'a> {
    pub ctx: &'a Context,
    client: GitHubSession,
}

pub(super) fn unavailable() -> McpError {
    invalid("GitHub request failed or returned an invalid response.")
}
pub(super) fn rows(v: &Value) -> Result<&[Value]> {
    v.as_array().map(Vec::as_slice).ok_or_else(unavailable)
}
pub(super) fn names(v: &Value, key: &str) -> Vec<Value> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x[key].as_str().map(Value::from))
        .collect()
}
pub(super) fn fields(v: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| v.get(*k).map(|x| ((*k).to_string(), x.clone())))
            .collect(),
    )
}

impl<'a> Api<'a> {
    pub async fn new(ctx: &'a Context) -> Result<Self> {
        let client = GitHubSession::open()
            .await
            .map_err(|_| invalid("GitHub credentials unavailable."))?;
        Ok(Self { ctx, client })
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        accept: &str,
    ) -> Result<Vec<u8>> {
        let query = path == "graphql"
            && body
                .and_then(|v| v["query"].as_str())
                .is_some_and(|q| q.starts_with("query("));
        let interactive = method != Method::GET && !query;
        if interactive {
            let c = &self.ctx.caller;
            let active = self
                .ctx
                .db
                .read(|db| Ok(lookup(db, &c.thread, &c.provider)?.0))
                .map_err(|_| denied())?;
            if active != *c
                || c.mode != "full-access"
                || c.interaction != "default"
                || origin(&c.root).await? != self.ctx.repo
            {
                return Err(denied());
            }
        }
        self.client
            .request(method, &self.ctx.repo, path, body, accept, interactive)
            .await
            .map_err(|_| unavailable())
    }
    pub async fn json(&self, method: Method, path: &str, body: Option<&Value>) -> ResultValue {
        let data = self
            .request(method, path, body, "application/vnd.github+json")
            .await?;
        if data.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&data).map_err(|_| unavailable())
    }
    pub async fn get(&self, path: &str) -> ResultValue {
        self.json(Method::GET, path, None).await
    }
    pub async fn graphql(&self, query: &str, vars: Value) -> ResultValue {
        let res = self
            .json(
                Method::POST,
                "graphql",
                Some(&json!({"query":query,"variables":vars})),
            )
            .await?;
        if !res["errors"].is_null() || !res["data"].is_object() {
            return Err(unavailable());
        }
        Ok(res["data"].clone())
    }
    pub async fn diff(&self, n: u64) -> Result<String> {
        let resp = self
            .request(
                Method::GET,
                &format!("pulls/{n}"),
                None,
                "application/vnd.github.diff",
            )
            .await?;
        String::from_utf8(resp).map_err(|_| unavailable())
    }
    pub async fn log(&self, job: u64) -> Result<String> {
        let resp = self
            .request(
                Method::GET,
                &format!("actions/jobs/{job}/logs"),
                None,
                "application/vnd.github+json",
            )
            .await?;
        Ok(String::from_utf8_lossy(&resp).into_owned())
    }

    pub async fn list(&self, args: &Value, issue: bool) -> ResultValue {
        let project = &self.ctx.caller.project;
        if args["cursors"]
            .as_object()
            .is_some_and(|m| m.keys().any(|k| k != project))
        {
            return Err(denied());
        }
        let cursor = if issue {
            &args["cursors"][project.as_str()]
        } else {
            &args["cursor"]
        };
        let state = match args["state"].as_str().unwrap_or("open") {
            "open" => "is:open",
            "closed" if issue => "is:closed",
            "closed" => "is:closed is:unmerged",
            "merged" if !issue => "is:merged",
            "all" => "",
            _ => return Err(denied()),
        };
        let involvement = match args["involvement"].as_str() {
            Some("reviewing") => "review-requested:@me",
            Some("authored") => "author:@me",
            _ => "",
        };
        let terms = args["query"]
            .as_str()
            .unwrap_or_default()
            .split_whitespace()
            .map(|word| Value::from(word).to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let kind = if issue { "issue" } else { "pr" };
        let q = format!(
            "repo:{} is:{kind} {state} {involvement} sort:updated-desc {terms}",
            self.ctx.repo
        );
        let fragment = if issue {
            "... on Issue { number url title state stateReason updatedAt author {login} labels(first:50){nodes{name}} assignees(first:25){nodes{login}} comments{totalCount} }"
        } else {
            "... on PullRequest { number url title state updatedAt author {login} headRefName baseRefName isDraft reviewDecision }"
        };
        let query = format!(
            "query($q:String!,$limit:Int!,$cursor:String){{ search(type:ISSUE,query:$q,first:$limit,after:$cursor){{pageInfo{{hasNextPage endCursor}} nodes{{ {fragment} }} }} }}"
        );
        let data = self
            .graphql(
                &query,
                json!({"q":q,"limit":args["limit"].as_u64().unwrap_or(30),"cursor":cursor}),
            )
            .await?;
        let results = &data["search"];
        let next = if results["pageInfo"]["hasNextPage"] == true {
            results["pageInfo"]["endCursor"].clone()
        } else {
            Value::Null
        };
        let mut entries = Vec::new();
        for raw in rows(&results["nodes"])? {
            let n = from_url(
                &self.ctx.repo,
                raw["url"].as_str().ok_or_else(unavailable)?,
                issue,
            )?;
            if raw["number"] != n {
                return Err(denied());
            }
            if issue {
                let mut entry = issues::entry(self.ctx, n, raw);
                entry["commentCount"] = raw["comments"]["totalCount"].clone();
                entries.push(entry);
            } else {
                let decision = match raw["reviewDecision"].as_str() {
                    Some("APPROVED") => Some("approved"),
                    Some("CHANGES_REQUESTED") => Some("changes-requested"),
                    Some("REVIEW_REQUIRED") => Some("review-required"),
                    _ => None,
                };
                entries.push(json!({"number":n,"title":raw["title"],"url":raw["url"],"author":raw["author"]["login"],
                    "headBranch":raw["headRefName"],"baseBranch":raw["baseRefName"],"state":raw["state"].as_str().ok_or_else(unavailable)?.to_ascii_lowercase(),
                    "isDraft":raw["isDraft"],"reviewDecision":decision,"checksState":null,"updatedAt":raw["updatedAt"]}));
            }
        }
        if issue {
            let mut cursors = json!({});
            if !next.is_null() {
                cursors[project.as_str()] = next;
            }
            Ok(json!({"issues":entries,"nextCursors":cursors,"errors":[]}))
        } else {
            Ok(json!({"pullRequests":entries,"nextCursor":next,"truncated":!next.is_null()}))
        }
    }
}
