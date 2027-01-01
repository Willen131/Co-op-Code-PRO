use super::*;

pub(super) async fn get(
    db: &SqliteKernel,
    api: &Api,
    p: &Value,
    item: &Value,
    issue: bool,
) -> Output {
    let project = listing::projects(db, p)?
        .into_iter()
        .next()
        .ok_or_else(invalid)?;
    let (viewer, repository) = tokio::try_join!(api.identity(), api.get(""))?;
    let login = required(&viewer, "viewer")?;
    let permissions = &repository["permissions"];
    let push = permissions["push"] == true || permissions["admin"] == true;
    let triage = push || permissions["triage"] == true;
    let mine = item["user"]["login"] == login;
    let comment = item["locked"] != true || push;
    let body = item["body"].as_str().unwrap_or_default();
    if issue {
        let mut result = listing::issue_entry(api, item, &project)?;
        result["capabilities"] = listing::issue_caps();
        result["viewerPermissions"] = json!({"setState":triage||mine,"comment":comment,"edit":mine||push,"labels":triage,"assignees":triage});
        result["viewer"] = json!(login);
        result["writable"] = json!(true);
        result["body"] = json!(body);
        result["states"] =
            json!(["open", "completed", "not_planned", "duplicate"].map(listing::issue_state));
        let n = number(item, false)?;
        let comments =
            reads::execute(api, "issues.comments", &json!({"cursor":"1"}), n, item).await?;
        result["comments"] = comments["comments"].clone();
        result["commentsCursor"] = comments["nextCursor"].clone();
        result["events"] = json!([]);
        result["linkedPullRequests"] = json!([]);
        return Ok(result);
    }
    let mut result = reads::summary(api, p, item)?;
    let checks = activity::checks(api, item).await?;
    let reviewers = rows(&item["requested_reviewers"])?
        .iter()
        .map(reads::actor)
        .collect::<Result<Vec<_>>>()?;
    let merge = json!({"merge":repository["allow_merge_commit"]==true,"squash":repository["allow_squash_merge"]==true,"rebase":repository["allow_rebase_merge"]==true});
    let actions = [
        "merge",
        "close",
        "reopen",
        "update-branch",
        "convert-to-draft",
        "ready-for-review",
    ];
    let verdicts = ["comment", "approve", "request-changes"];
    let allowed = if push {
        actions.to_vec()
    } else if mine {
        vec!["close", "reopen", "convert-to-draft", "ready-for-review"]
    } else {
        Vec::new()
    };
    let votes = if !comment {
        Vec::new()
    } else if mine {
        vec!["comment"]
    } else {
        verdicts.to_vec()
    };
    result["capabilities"] = json!({"diff":true,"comment":true,"actions":actions,"mergeMethods":["merge","squash","rebase"],
        "updateMethods":["merge","rebase"],"search":false,"reactions":true,"viewedFiles":"host","labels":true,"withheldFileDiff":true,
        "review":{"inlineComment":true,"rangeComment":true,"reply":true,"resolve":true,"verdicts":verdicts},
        "reviewers":{"request":true,"listCandidates":true},"edit":{"changeRequest":true,"comment":true,"maintainerEdits":true}});
    result["viewerPermissions"] = json!({"actions":allowed,"comment":comment,"resolve":mine||push,
        "verdicts":votes,"requestReviewers":mine||triage,"labels":triage,"editChangeRequest":mine||push,"maintainerEdits":mine});
    result["viewer"] = json!(login);
    result["projectTitle"] = json!(project.title);
    result["workspaceRoot"] = json!(project.root);
    result["body"] = json!(body);
    result["mergeability"] = json!(match item["mergeable"].as_bool() {
        Some(true) => "mergeable",
        Some(false) => "conflicting",
        None => "unknown",
    });
    result["reviewers"] = json!(reviewers);
    result["labels"] = json!(rows(&item["labels"])?);
    result["checks"] = checks["checks"].clone();
    result["mergeCapabilities"] = merge;
    result["headRepositoryNameWithOwner"] = item["head"]["repo"]["full_name"].clone();
    if let Some(flag) = item["maintainer_can_modify"].as_bool() {
        result["maintainerCanModify"] = json!(flag);
    }
    for key in ["additions", "deletions", "changedFiles"] {
        if !result[key].is_u64() {
            return Err(unavailable());
        }
    }
    Ok(result)
}

const THREAD: &str = "query($id:ID!,$after:String!){node(id:$id){... on PullRequestReviewThread{pullRequest{id} comments(first:50,after:$after){nodes{id author{login avatarUrl} body createdAt lastEditedAt url viewerCanUpdate pullRequestReview{url}} pageInfo{hasNextPage endCursor}}}}}";

fn graph_actor(v: &Value) -> Output {
    if v.is_null() {
        return Ok(Value::Null);
    }
    Ok(json!({"login":required(v,"login")?,"name":v["name"],"avatarUrl":v["avatarUrl"]}))
}

fn thread_comments(page: &Value) -> Output {
    let comments=rows(&page["nodes"])?.iter().map(|row|{
        Ok(json!({"id":required(row,"id")?,"author":graph_actor(&row["author"])?,"body":row["body"],
            "createdAt":required(row,"createdAt")?,"editedAt":row["lastEditedAt"],"url":row["url"],
            "reviewUrl":row["pullRequestReview"]["url"],"canEdit":row["viewerCanUpdate"]==true}))
    }).collect::<Result<Vec<_>>>()?;
    let more = page["pageInfo"]["hasNextPage"]
        .as_bool()
        .ok_or_else(unavailable)?;
    let cursor = if more {
        json!(required(&page["pageInfo"], "endCursor")?)
    } else {
        Value::Null
    };
    Ok(json!({"comments":comments,"nextCursor":cursor}))
}

pub(super) async fn thread(api: &Api, p: &Value, item: &Value) -> Output {
    let id = required(p, "threadId")?;
    let cursor = required(p, "cursor")?;
    let data = activity::graphql(api, THREAD, json!({"id":id,"after":cursor})).await?;
    if data["node"]["pullRequest"]["id"] != required(item, "node_id")? {
        return Err(invalid());
    }
    thread_comments(&data["node"]["comments"])
}

const ACTIVITY:&str="query($id:ID!){node(id:$id){... on PullRequest{
comments(first:100){totalCount pageInfo{hasNextPage} nodes{id author{login avatarUrl} body createdAt lastEditedAt url viewerCanUpdate}}
reviewThreads(first:50){pageInfo{hasNextPage} nodes{id path line diffSide isResolved isOutdated viewerCanResolve comments(first:20){totalCount nodes{id author{login avatarUrl} body createdAt lastEditedAt url viewerCanUpdate pullRequestReview{url}} pageInfo{hasNextPage endCursor}}}}
commits(first:100){nodes{commit{oid messageHeadline committedDate additions deletions}}}
}}}";

pub(super) async fn activity_view(api: &Api, item: &Value) -> Output {
    let data = activity::graphql(api, ACTIVITY, json!({"id":required(item,"node_id")?})).await?;
    let pr = &data["node"];
    let mut comments = Vec::new();
    for v in rows(&pr["comments"]["nodes"])? {
        comments.push(json!({"id":required(v,"id")?,"kind":"issue-comment","author":graph_actor(&v["author"])?,
            "body":v["body"],"createdAt":required(v,"createdAt")?,"editedAt":v["lastEditedAt"],"url":v["url"],
            "path":null,"reviewState":null,"canEdit":v["viewerCanUpdate"]==true}));
    }
    let mut threads = Vec::new();
    for row in rows(&pr["reviewThreads"]["nodes"])? {
        let mut entry = thread_comments(&row["comments"])?;
        entry["id"] = json!(required(row, "id")?);
        entry["path"] = json!(required(row, "path")?);
        entry["line"] = row["line"].clone();
        entry["side"] = json!(required(row, "diffSide")?.to_lowercase());
        entry["isResolved"] = row["isResolved"].clone();
        entry["isOutdated"] = row["isOutdated"].clone();
        entry["canResolve"] = row["viewerCanResolve"].clone();
        entry["commentCount"] = row["comments"]["totalCount"].clone();
        if let Some(cursor) = entry
            .as_object_mut()
            .and_then(|m| m.remove("nextCursor"))
            .filter(|v| v.is_string())
        {
            entry["nextCommentsCursor"] = cursor;
        }
        threads.push(entry);
    }
    let commits = rows(&pr["commits"]["nodes"])?
        .iter()
        .map(|row| &row["commit"])
        .collect::<Vec<_>>();
    Ok(
        json!({"comments":comments,"commentCount":pr["comments"]["totalCount"],"commentsTruncated":pr["comments"]["pageInfo"]["hasNextPage"],
        "reviewThreads":threads,"reviewThreadsTruncated":pr["reviewThreads"]["pageInfo"]["hasNextPage"],"commits":commits}),
    )
}
