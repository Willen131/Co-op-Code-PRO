use super::*;

pub(super) async fn graphql(api: &Api, query: &str, variables: Value) -> Output {
    let v = api
        .json(
            Method::POST,
            "graphql",
            Some(&json!({"query":query,"variables":variables})),
        )
        .await?;
    if v.get("errors").is_some() || !v["data"].is_object() {
        return Err(unavailable());
    }
    Ok(v["data"].clone())
}

pub(super) async fn viewed(api: &Api, item: &Value) -> Output {
    let id = required(item, "node_id")?;
    let mut cursor = Value::Null;
    let mut files = Vec::new();
    for _ in 0..30 {
        let response=graphql(api,"query($id:ID!,$after:String){node(id:$id){... on PullRequest{files(first:100,after:$after){nodes{path viewerViewedState}pageInfo{hasNextPage endCursor}}}}}",json!({"id":id,"after":cursor})).await?;
        let page = &response["node"]["files"];
        for row in rows(&page["nodes"])? {
            let state = required(row, "viewerViewedState")?.to_ascii_lowercase();
            if !matches!(state.as_str(), "viewed" | "unviewed" | "dismissed") {
                return Err(unavailable());
            }
            files.push(json!({"path":required(row,"path")?,"state":state}));
        }
        if !page["pageInfo"]["hasNextPage"]
            .as_bool()
            .ok_or_else(unavailable)?
        {
            return Ok(json!({"files":files,"truncated":false}));
        }
        cursor = json!(required(&page["pageInfo"], "endCursor")?);
    }
    Ok(json!({"files":files,"truncated":true}))
}

pub(super) async fn mark(api: &Api, item: &Value, p: &Value) -> Output {
    let id = required(item, "node_id")?;
    let files = p["files"]
        .as_array()
        .filter(|a| a.len() <= 500)
        .ok_or_else(invalid)?;
    let mut batch = Vec::new();
    for f in files {
        let path = required(f, "path")?;
        if path.encode_utf16().count() > 4096
            || optional(f, "revision")?.is_some_and(|v| v.len() > 256)
        {
            return Err(invalid());
        }
        let op = if f["viewed"].as_bool().ok_or_else(invalid)? {
            "markFileAsViewed"
        } else {
            "unmarkFileAsViewed"
        };
        batch.push((op, path));
    }
    for (op, path) in batch {
        let query = format!(
            "mutation($id:ID!,$path:String!){{{op}(input:{{pullRequestId:$id,path:$path}}){{clientMutationId}}}}"
        );
        let result = graphql(api, &query, json!({"id":id,"path":path})).await?;
        if !result[op].is_object() {
            return Err(unavailable());
        }
    }
    Ok(Value::Null)
}

pub(super) async fn react(api: &Api, item: &Value, p: &Value) -> Output {
    let parent = required(item, "node_id")?;
    let id = optional(p, "subjectId")?.unwrap_or(parent);
    let content = match required(p, "content")? {
        "thumbs-up" => "THUMBS_UP",
        "thumbs-down" => "THUMBS_DOWN",
        "laugh" => "LAUGH",
        "hooray" => "HOORAY",
        "confused" => "CONFUSED",
        "heart" => "HEART",
        "rocket" => "ROCKET",
        "eyes" => "EYES",
        _ => return Err(invalid()),
    };
    let op = if p["reacted"].as_bool().ok_or_else(invalid)? {
        "addReaction"
    } else {
        "removeReaction"
    };
    if parent != id {
        let response=graphql(api,"query($id:ID!){node(id:$id){... on IssueComment{issue{id}} ... on PullRequestReviewComment{pullRequest{id}} ... on PullRequestReview{pullRequest{id}}}}",json!({"id":id})).await?;
        let node = &response["node"];
        if node["issue"]["id"] != parent && node["pullRequest"]["id"] != parent {
            return Err(invalid());
        }
    }
    let query = format!(
        "mutation($id:ID!,$content:ReactionContent!){{{op}(input:{{subjectId:$id,content:$content}}){{subject{{... on Node{{id}}}}}}}}"
    );
    let response = graphql(api, &query, json!({"id":id,"content":content})).await?;
    if response[op]["subject"]["id"] != id {
        return Err(unavailable());
    }
    Ok(Value::Null)
}

pub(super) async fn checks(api: &Api, item: &Value) -> Output {
    let sha = required(&item["head"], "sha")?;
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(unavailable());
    }
    let mut checks = Vec::new();
    let runs = api
        .get(&format!("commits/{sha}/check-runs?per_page=100"))
        .await?;
    let list = rows(&runs["check_runs"])?;
    if runs["total_count"] != list.len() {
        return Err(unavailable());
    }
    for row in list {
        let status = match row["conclusion"].as_str() {
            Some("success" | "failure" | "skipped" | "neutral" | "cancelled") => {
                required(row, "conclusion")?
            }
            Some("action_required") => "action-required",
            Some("timed_out" | "startup_failure" | "stale") => "failure",
            _ => "pending",
        };
        checks.push(json!({"name":required(row,"name")?,"status":status,"description":row["output"]["title"],"url":row["details_url"]}));
    }
    let statuses = api
        .get(&format!("commits/{sha}/status?per_page=100"))
        .await?;
    for row in rows(&statuses["statuses"])? {
        let state = match row["state"].as_str() {
            Some("success") => "success",
            Some("failure" | "error") => "failure",
            _ => "pending",
        };
        checks.push(json!({"name":required(row,"context")?,"status":state,"description":row["description"],"url":row["target_url"]}));
    }
    let state = if item["merged"] == true {
        "merged"
    } else {
        required(item, "state")?
    };
    Ok(json!({"checks":checks,"state":state}))
}
