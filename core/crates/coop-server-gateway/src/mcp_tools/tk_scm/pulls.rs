use super::*;
use api::{Api, fields, names, rows, unavailable};
use reqwest::Method;

pub(super) fn verify(ctx: &Context, pr: &Value) -> Result<u64> {
    let n = from_url(
        &ctx.repo,
        pr["html_url"].as_str().ok_or_else(unavailable)?,
        false,
    )?;
    if pr["number"] != n
        || !pr["base"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case(&ctx.repo))
    {
        return Err(denied());
    }
    Ok(n)
}

// GitHub also accepts "other-owner:branch" as a PR head. Only a local branch is valid here.
pub(super) fn local_branch(branch: &str) -> bool {
    !branch.is_empty()
        && !branch.starts_with('-')
        && !branch.starts_with('/')
        && !branch.ends_with('/')
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("@{")
        && !branch.contains("//")
        && !branch
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || ":~^?*[\\".contains(c))
}

async fn branch_pr(api: &Api<'_>) -> Result<Option<u64>> {
    let ctx = api.ctx;
    let branch = ctx
        .caller
        .branch
        .as_deref()
        .filter(|s| local_branch(s))
        .ok_or_else(|| invalid("No thread branch. Specify a PR number."))?;
    let (owner, _) = ctx.repo.split_once('/').ok_or_else(denied)?;
    let mut url = reqwest::Url::parse("https://api.github.com/").map_err(|_| unavailable())?;
    url.query_pairs_mut()
        .append_pair("head", &format!("{owner}:{branch}"))
        .append_pair("state", "open");
    let result = api
        .get(&format!("pulls?{}", url.query().ok_or_else(unavailable)?))
        .await?;
    match rows(&result)? {
        [] => Ok(None),
        [pr] if pr["head"]["ref"] == branch
            && pr["head"]["repo"]["full_name"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&ctx.repo)) =>
        {
            Ok(Some(verify(ctx, pr)?))
        }
        _ => Err(invalid("Ambiguous branch. Specify a PR number.")),
    }
}

async fn create(api: &Api<'_>, args: &Value) -> ResultValue {
    let ctx = api.ctx;
    let (n, created) = if let Some(n) = branch_pr(api).await? {
        (n, false)
    } else {
        let mut payload = fields(args, &["title", "body", "draft", "base"]);
        payload["head"] = json!(ctx.caller.branch);
        if payload["base"].is_null() {
            let repo = api.get("").await?;
            payload["base"] = json!(repo["default_branch"].as_str().ok_or_else(unavailable)?);
        }
        let pr = api.json(Method::POST, "pulls", Some(&payload)).await?;
        (verify(ctx, &pr)?, true)
    };
    let mut result = ctx.identity(n, false);
    result["created"] = json!(created);
    if links::single(ctx, n, "created").is_err() {
        result["next"] =
            json!("The PR exists. Call link_pull_request with its URL to retry linking.")
    }
    Ok(result)
}

pub(super) fn review(args: &Value, sha: &str) -> ResultValue {
    let event = match args["verdict"].as_str() {
        Some("approve") => "APPROVE",
        Some("request-changes") => "REQUEST_CHANGES",
        Some("comment") => "COMMENT",
        _ => return Err(denied()),
    };
    let mut payload = fields(args, &["body"]);
    payload["event"] = json!(event);
    payload["commit_id"] = json!(sha);
    let mut comments = Vec::new();
    for c in args["comments"].as_array().into_iter().flatten() {
        let mut item = fields(c, &["path", "line", "body"]);
        let side = if c["side"] == "old" { "LEFT" } else { "RIGHT" };
        item["side"] = json!(side);
        if let Some(start) = c["startLine"].as_u64() {
            if start >= c["line"].as_u64().ok_or_else(denied)? {
                return Err(invalid("startLine must precede line."));
            }
            item["start_line"] = json!(start);
            item["start_side"] = json!(side);
        }
        comments.push(item);
    }
    if !comments.is_empty() {
        payload["comments"] = json!(comments)
    }
    Ok(payload)
}

fn summary(pr: &Value) -> Value {
    let merge = match pr["mergeable"].as_bool() {
        Some(true) => "mergeable",
        Some(false) => "conflicting",
        None => "unknown",
    };
    let state = if pr["merged"] == true {
        "merged"
    } else {
        pr["state"].as_str().unwrap_or("open")
    };
    json!({"title":pr["title"],"body":pr["body"].as_str().unwrap_or_default(),"state":state,
        "isDraft":pr["draft"],"author":pr["user"]["login"],"headBranch":pr["head"]["ref"],"baseBranch":pr["base"]["ref"],
        "headSha":pr["head"]["sha"],"mergeability":merge,"behindBy":null,"autoMergeEnabled":pr["auto_merge"].is_object(),
        "additions":pr["additions"],"deletions":pr["deletions"],"changedFiles":pr["changed_files"],
        "labels":names(&pr["labels"],"name"),"reviewers":names(&pr["requested_reviewers"],"login")})
}

async fn conversation(api: &Api<'_>, n: u64, args: &Value) -> ResultValue {
    let (owner, repo) = api.ctx.repo.split_once('/').ok_or_else(denied)?;
    let data=api.graphql("query($owner:String!,$repo:String!,$number:Int!,$cursor:String){
        repository(owner:$owner,name:$repo){pullRequest(number:$number){
          comments(last:50){nodes{id body createdAt author{login}} pageInfo{hasPreviousPage}}
          reviews(last:50){nodes{id body createdAt author{login} state} pageInfo{hasPreviousPage}}
          reviewThreads(first:30,after:$cursor){pageInfo{hasNextPage endCursor} nodes{
            id path line isOutdated isResolved comments(first:20){nodes{body createdAt author{login}} pageInfo{hasNextPage}}
          }}
        }}
    }",json!({"owner":owner,"repo":repo,"number":n,"cursor":args["cursor"]})).await?;
    let pr = &data["repository"]["pullRequest"];
    let mut comments = Vec::new();
    let mut truncated = false;
    for (key, kind) in [("comments", "issue-comment"), ("reviews", "review")] {
        truncated |= pr[key]["pageInfo"]["hasPreviousPage"] == true;
        if args["cursor"].is_null() {
            for raw in rows(&pr[key]["nodes"])? {
                comments.push(json!({"id":raw["id"],"kind":kind,"path":null,"reviewState":raw["state"],"author":raw["author"]["login"],"body":raw["body"],"createdAt":raw["createdAt"]}));
            }
        }
    }
    comments.sort_by(|a, b| a["createdAt"].as_str().cmp(&b["createdAt"].as_str()));
    let mut hidden = 0;
    let mut threads = Vec::new();
    for thread in rows(&pr["reviewThreads"]["nodes"])? {
        if thread["isResolved"] == true && args["includeResolved"] != true {
            hidden += 1;
            continue;
        }
        let mut entry = fields(thread, &["id", "path", "line", "isOutdated", "isResolved"]);
        entry["comments"]=Value::Array(rows(&thread["comments"]["nodes"])?.iter().map(|v|json!({"author":v["author"]["login"],"body":v["body"],"createdAt":v["createdAt"]})).collect());
        entry["moreComments"] = thread["comments"]["pageInfo"]["hasNextPage"].clone();
        threads.push(entry);
    }
    let page = &pr["reviewThreads"]["pageInfo"];
    let next = if page["hasNextPage"] == true {
        page["endCursor"].clone()
    } else {
        Value::Null
    };
    Ok(
        json!({"comments":comments,"reviewThreads":threads,"hiddenResolvedThreads":hidden,"truncated":truncated||!next.is_null(),"nextCursor":next}),
    )
}

pub(super) fn diff_page(diff: &str, start: usize) -> ResultValue {
    let mut end = diff.len().min(start.saturating_add(100_000));
    while !diff.is_char_boundary(end) {
        end -= 1
    }
    let patch = diff
        .get(start..end)
        .ok_or_else(|| invalid("Invalid diff offset."))?;
    let next = (end < diff.len()).then(|| end.to_string());
    Ok(json!({"patch":patch,"truncated":next.is_some(),"nextCursor":next}))
}

async fn read(api: &Api<'_>, n: u64, sha: &str, pr: &Value, args: &Value) -> ResultValue {
    let mut result = api.ctx.identity(n, false);
    let default = json!(["summary", "checks"]);
    let sections = rows(args.get("sections").unwrap_or(&default))?;
    if !args["cursor"].is_null()
        && (sections.len() != 1 || !matches!(sections[0].as_str(), Some("conversation" | "diff")))
    {
        return Err(invalid("Use cursor with only conversation or diff."));
    }
    for key in sections {
        let key = key.as_str().ok_or_else(denied)?;
        if result.get(key).is_some() {
            continue;
        }
        result[key] = match key {
            "summary" => summary(pr),
            "checks" => Value::Array(ci::checks(api, sha).await?),
            "conversation" => conversation(api, n, args).await?,
            "diff" => {
                let start = args["cursor"]
                    .as_str()
                    .map(|s| s.parse().map_err(|_| invalid("Invalid diff cursor.")))
                    .transpose()?
                    .unwrap_or(0);
                diff_page(&api.diff(n).await?, start)?
            }
            _ => return Err(denied()),
        };
    }
    Ok(result)
}

pub(super) fn verify_review_thread(pr: &Value, data: &Value) -> Result<()> {
    let id = pr["node_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(denied)?;
    if data["node"]["pullRequest"]["id"] != id {
        return Err(denied());
    }
    Ok(())
}

async fn respond(api: &Api<'_>, pr: &Value, n: u64, args: &Value) -> Result<()> {
    let Some(thread) = args["reviewThreadId"].as_str() else {
        if args.get("resolved").is_some() || !args["body"].is_string() {
            return Err(invalid("Supply a comment body or reviewThreadId."));
        }
        api.json(
            Method::POST,
            &format!("issues/{n}/comments"),
            Some(&fields(args, &["body"])),
        )
        .await?;
        return Ok(());
    };
    if args.get("body").is_none() && args.get("resolved").is_none() {
        return Err(invalid("Supply body or resolved."));
    }
    let vars = json!({"id":thread});
    let data = api
        .graphql(
            "query($id:ID!){node(id:$id){... on PullRequestReviewThread{pullRequest{id}}}}",
            vars.clone(),
        )
        .await?;
    verify_review_thread(pr, &data)?;
    if let Some(body) = args.get("body") {
        let data=api.graphql("mutation($id:ID!,$body:String!){addPullRequestReviewThreadReply(input:{pullRequestReviewThreadId:$id,body:$body}){comment{id}}}",
            json!({"id":thread,"body":body})).await?;
        if !data["addPullRequestReviewThreadReply"]["comment"]["id"].is_string() {
            return Err(unavailable());
        }
    }
    if let Some(resolved) = args["resolved"].as_bool() {
        let op = if resolved {
            "resolveReviewThread"
        } else {
            "unresolveReviewThread"
        };
        let query =
            format!("mutation($id:ID!){{{op}(input:{{threadId:$id}}){{thread{{isResolved}}}}}}");
        let data = api.graphql(&query, vars).await;
        if !data.is_ok_and(|v| v[op]["thread"]["isResolved"] == resolved) {
            return Err(if args.get("body").is_some() {
                invalid("Reply posted. Retry only the resolution change.")
            } else {
                unavailable()
            });
        }
    }
    Ok(())
}

async fn update(api: &Api<'_>, pr: &Value, n: u64, args: &Value) -> Result<()> {
    let patch = fields(args, &["title", "body", "state"]);
    let mut reviewers = Vec::new();
    let mut teams = Vec::new();
    for reviewer in args["requestReviewers"].as_array().into_iter().flatten() {
        let login = reviewer.as_str().ok_or_else(denied)?.trim();
        if let Some((org, team)) = login.split_once('/') {
            if !api
                .ctx
                .repo
                .split_once('/')
                .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(org))
                || team.is_empty()
                || team.contains('/')
            {
                return Err(invalid(
                    "Reviewer team must belong to this repository owner.",
                ));
            }
            teams.push(team);
        } else {
            reviewers.push(login)
        }
    }
    if patch == json!({})
        && ["addLabels", "removeLabels", "requestReviewers", "ready"]
            .iter()
            .all(|k| args.get(*k).is_none())
    {
        return Err(invalid("Supply a PR change."));
    }
    let mut remove = Vec::new();
    for label in args["removeLabels"].as_array().into_iter().flatten() {
        let name = label.as_str().ok_or_else(denied)?;
        if args["addLabels"].as_array().is_some_and(|labels| {
            labels
                .iter()
                .any(|l| l.as_str().is_some_and(|s| s.eq_ignore_ascii_case(name)))
        }) {
            return Err(invalid("Conflicting label changes."));
        }
        if let Some(v) = rows(&pr["labels"])?.iter().find(|v| {
            v["name"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(name))
        }) {
            remove.push(v["node_id"].as_str().ok_or_else(unavailable)?);
        }
    }
    if patch != json!({}) {
        api.json(Method::PATCH, &format!("pulls/{n}"), Some(&patch))
            .await?;
    }
    if let Some(labels) = args.get("addLabels") {
        api.json(
            Method::POST,
            &format!("issues/{n}/labels"),
            Some(&json!({"labels":labels})),
        )
        .await?;
    }
    if !remove.is_empty() {
        api.graphql("mutation($id:ID!,$labels:[ID!]!){removeLabelsFromLabelable(input:{labelableId:$id,labelIds:$labels}){clientMutationId}}",json!({"id":pr["node_id"],"labels":remove})).await?;
    }
    if !reviewers.is_empty() || !teams.is_empty() {
        api.json(
            Method::POST,
            &format!("pulls/{n}/requested_reviewers"),
            Some(&json!({"reviewers":reviewers,"team_reviewers":teams})),
        )
        .await?;
    }
    if let Some(ready) = args["ready"].as_bool()
        && pr["draft"] == ready
    {
        let op = if ready {
            "markPullRequestReadyForReview"
        } else {
            "convertPullRequestToDraft"
        };
        let query = format!(
            "mutation($id:ID!){{{op}(input:{{pullRequestId:$id}}){{pullRequest{{isDraft}}}}}}"
        );
        let result = api.graphql(&query, json!({"id":pr["node_id"]})).await?;
        if result[op]["pullRequest"]["isDraft"] != !ready {
            return Err(unavailable());
        }
    }
    Ok(())
}

pub(super) async fn execute(api: &Api<'_>, name: &str, args: &Value) -> ResultValue {
    let ctx = api.ctx;
    if name == "pull_request_create" {
        return create(api, args).await;
    }
    let n = if args.get("number").is_some() || args.get("url").is_some() {
        ctx.number(args, false)?
    } else {
        branch_pr(api)
            .await?
            .ok_or_else(|| invalid("No open PR on this thread branch."))?
    };
    let path = format!("pulls/{n}");
    let pr = api.get(&path).await?;
    if verify(ctx, &pr)? != n {
        return Err(denied());
    }
    let sha = pr["head"]["sha"]
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(unavailable)?;
    let mut result = ctx.identity(n, false);
    match name {
        "pull_request_read" => return read(api, n, sha, &pr, args).await,
        "read_pull_request_guide" => {
            let raw:Option<String>=ctx.db.read(|db|Ok(db.query_row("SELECT (SELECT guide_json FROM pull_request_review_guides WHERE host=?1 AND repository=?2 COLLATE NOCASE AND number=?3)",(HOST,&ctx.repo,n),|r|r.get(0))?)).map_err(|_|invalid("Guide unavailable."))?;
            let guide: Value = raw
                .map(|s| serde_json::from_str(&s))
                .transpose()?
                .unwrap_or(Value::Null);
            result["currentHeadSha"] = json!(sha);
            result["stale"] = json!(guide.is_object() && guide["headSha"] != sha);
            result["guide"] = guide;
            result["run"] = Value::Null;
        }
        "ci_logs" | "ci_rerun" => result["checks"] = ci::execute(api, sha, name, args).await?,
        "pull_request_update" => update(api, &pr, n, args).await?,
        "pull_request_respond" => {
            respond(api, &pr, n, args).await?;
            result["replied"] = json!(args.get("body").is_some());
            result["resolved"] = args["resolved"].clone();
        }
        "pull_request_review" => {
            api.json(
                Method::POST,
                &format!("{path}/reviews"),
                Some(&review(args, sha)?),
            )
            .await?;
        }
        "pull_request_merge" => {
            if args["expectedHeadSha"] != sha {
                return Err(invalid("The PR head has changed."));
            }
            let mut payload = json!({"sha":sha});
            if let Some(method) = args.get("method") {
                payload["merge_method"] = method.clone();
            }
            let res = api
                .json(Method::PUT, &format!("{path}/merge"), Some(&payload))
                .await?;
            if res["merged"] != true {
                return Err(invalid("The PR was not merged."));
            }
            result["state"] = json!("merged");
        }
        _ => return Err(denied()),
    }
    Ok(result)
}
