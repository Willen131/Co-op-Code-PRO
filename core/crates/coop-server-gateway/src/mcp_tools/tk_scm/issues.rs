use super::*;
use api::{Api, fields, names, rows, unavailable};
use reqwest::Method;

fn state(reason: &str) -> Value {
    match reason {
        "OPEN" => json!({"category":"open","name":"Open"}),
        "COMPLETED" => json!({"category":"closed","name":"Completed","closeReason":"completed"}),
        "NOT_PLANNED" => {
            json!({"category":"closed","name":"Not planned","closeReason":"not-planned"})
        }
        "DUPLICATE" => json!({"category":"closed","name":"Duplicate","closeReason":"duplicate"}),
        _ => json!({"category":"closed","name":"Closed"}),
    }
}

pub(super) fn entry(ctx: &Context, n: u64, raw: &Value) -> Value {
    let mut out = ctx.identity(n, true);
    out["displayKey"] = json!(format!("#{n}"));
    out["title"] = raw["title"].clone();
    out["author"] = raw["author"]["login"].clone();
    out["updatedAt"] = raw["updatedAt"].clone();
    out["state"] = state(if raw["state"] == "OPEN" {
        "OPEN"
    } else {
        raw["stateReason"].as_str().unwrap_or_default()
    });
    out["labels"] = json!(names(&raw["labels"]["nodes"], "name"));
    out["assignees"] = json!(names(&raw["assignees"]["nodes"], "login"));
    out
}

async fn read(api: &Api<'_>, n: u64, cursor: &Value) -> ResultValue {
    let (owner, repo) = api.ctx.repo.split_once('/').ok_or_else(denied)?;
    let data = api
        .graphql(
            "query($owner:String!,$repo:String!,$n:Int!,$before:String){
        repository(owner:$owner,name:$repo){issue(number:$n){
          number url title author{login} body createdAt updatedAt closedAt state stateReason
          labels(first:100){nodes{name}} assignees(first:100){nodes{login}}
          comments(last:100,before:$before){pageInfo{hasPreviousPage startCursor} nodes{id author{login} body createdAt}}
          closedByPullRequestsReferences(first:100,includeClosedPrs:true){nodes{url title state}}
        }}}",
            json!({"owner":owner,"repo":repo,"n":n,"before":cursor}),
        )
        .await?;
    let raw = &data["repository"]["issue"];
    if raw["number"] != n
        || from_url(
            &api.ctx.repo,
            raw["url"].as_str().ok_or_else(unavailable)?,
            true,
        )? != n
    {
        return Err(denied());
    }
    let mut out = entry(api.ctx, n, raw);
    for k in ["createdAt", "closedAt", "body"] {
        out[k] = raw[k].clone();
    }
    out["writable"] =
        json!(api.ctx.caller.mode == "full-access" && api.ctx.caller.interaction == "default");
    out["capabilities"] = json!({"create":true,"edit":false,"comment":true,"labels":true,"assignees":true,"reactions":false,"templates":false,"linkedPullRequests":true,"events":false,"search":true});
    out["states"] = json!(["OPEN", "COMPLETED", "NOT_PLANNED", "DUPLICATE"].map(state));
    out["comments"]=Value::Array(rows(&raw["comments"]["nodes"])?.iter().map(|v|
        json!({"id":v["id"],"author":v["author"]["login"],"body":v["body"],"createdAt":v["createdAt"]})).collect());
    out["commentsTruncated"] = raw["comments"]["pageInfo"]["hasPreviousPage"].clone();
    if out["commentsTruncated"] == true {
        out["nextCursor"] = raw["comments"]["pageInfo"]["startCursor"].clone();
    }
    out["linkedPullRequests"]=Value::Array(raw["closedByPullRequestsReferences"]["nodes"].as_array().into_iter().flatten().map(|v|
        json!({"title":v["title"],"url":v["url"],"state":v["state"].as_str().unwrap_or_default().to_ascii_lowercase(),"closesIssue":true})).collect());
    Ok(out)
}

pub(super) fn verify(repo: &str, n: u64, raw: &Value) -> Result<()> {
    // GitHub's /issues endpoint also accepts pull request numbers.
    if raw.get("pull_request").is_some()
        || raw["number"] != n
        || from_url(
            repo,
            raw["html_url"].as_str().ok_or_else(unavailable)?,
            true,
        )? != n
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) async fn execute(api: &Api<'_>, name: &str, args: &Value) -> ResultValue {
    let ctx = api.ctx;
    if name == "create_issue" {
        let raw = api
            .json(
                Method::POST,
                "issues",
                Some(&fields(args, &["title", "body", "labels", "assignees"])),
            )
            .await?;
        let n = raw["number"].as_u64().ok_or_else(unavailable)?;
        verify(&ctx.repo, n, &raw)?;
        let mut out = ctx.identity(n, true);
        out["displayKey"] = json!(format!("#{n}"));
        return Ok(out);
    }
    let n = ctx.number(args, true)?;
    if name == "read_issue" {
        return read(api, n, &args["cursor"]).await;
    }
    let path = format!("issues/{n}");
    let raw = api.get(&path).await?;
    verify(&ctx.repo, n, &raw)?;
    match name {
        "link_issue" => {
            return links::issue(ctx, n, Some(raw["title"].as_str().ok_or_else(unavailable)?));
        }
        "comment_on_issue" => {
            api.json(
                Method::POST,
                &format!("{path}/comments"),
                Some(&fields(args, &["body"])),
            )
            .await?;
        }
        "set_issue_state" => {
            let patch = match args["state"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "open" => json!({"state":"open"}),
                "completed" | "closed" => json!({"state":"closed","state_reason":"completed"}),
                "not planned" => json!({"state":"closed","state_reason":"not_planned"}),
                "duplicate" => json!({"state":"closed","state_reason":"duplicate"}),
                _ => return Err(invalid("Use a state returned by read_issue.")),
            };
            let updated = api.json(Method::PATCH, &path, Some(&patch)).await?;
            verify(&ctx.repo, n, &updated)?;
        }
        _ => return Err(denied()),
    }
    Ok(ctx.identity(n, true))
}
