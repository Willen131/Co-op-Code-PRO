use super::*;

fn body(p: &Value, empty: bool) -> Result<&str> {
    p["body"]
        .as_str()
        .filter(|s| (empty || !s.is_empty()) && s.encode_utf16().count() <= 65536)
        .ok_or_else(invalid)
}

fn names<'a>(p: &'a Value, key: &str, min: usize, max: usize) -> Result<&'a [Value]> {
    p[key]
        .as_array()
        .filter(|a| {
            (min..=max).contains(&a.len())
                && a.iter()
                    .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
        })
        .map(Vec::as_slice)
        .ok_or_else(invalid)
}

fn update(p: &Value, issue: bool) -> Output {
    let mut changes = json!({});
    if p.get("title").is_some() {
        let title = required(p, "title")?.trim();
        if title.encode_utf16().count() > 1024 {
            return Err(invalid());
        }
        changes["title"] = json!(title);
    }
    if p.get("body").is_some() {
        changes["body"] = json!(body(p, true)?);
    }
    if issue {
        for (key, max) in [("assignees", 25), ("labels", 50)] {
            if p.get(key).is_some() {
                changes[key] = json!(names(p, key, 0, max)?);
            }
        }
    } else if p.get("maintainerCanModify").is_some() {
        changes["maintainer_can_modify"] =
            json!(p["maintainerCanModify"].as_bool().ok_or_else(invalid)?);
    }
    if changes == json!({}) {
        return Err(invalid());
    }
    Ok(changes)
}

fn line(position: &Value) -> Result<(&'static str, u64)> {
    let side = match position["kind"].as_str() {
        Some("added") => "RIGHT",
        Some("deleted") => "LEFT",
        Some("context") if position["side"] == "left" => "LEFT",
        Some("context") if position["side"] == "right" => "RIGHT",
        _ => return Err(invalid()),
    };
    let key = if side == "LEFT" { "oldLine" } else { "newLine" };
    Ok((side, positive(position[key].as_u64().ok_or_else(invalid)?)?))
}

pub(super) fn review(p: &Value, sha: &str) -> Output {
    let event = match required(p, "verdict")? {
        "approve" => "APPROVE",
        "comment" => "COMMENT",
        "request-changes" => "REQUEST_CHANGES",
        _ => return Err(invalid()),
    };
    let mut comments = Vec::new();
    for row in p["comments"].as_array().ok_or_else(invalid)? {
        let (side, end) = line(&row["position"])?;
        let mut item =
            json!({"path":required(row,"path")?,"line":end,"side":side,"body":body(row,false)?});
        if let Some(start) = row.get("startPosition") {
            let (left, first) = line(start)?;
            if left != side || first >= end {
                return Err(invalid());
            }
            item["start_line"] = json!(first);
            item["start_side"] = json!(side);
        }
        comments.push(item);
    }
    Ok(json!({"commit_id":sha,"body":body(p,true)?,"comments":comments,"event":event}))
}

async fn thread_mutation(api: &Api, method: &str, p: &Value, item: &Value) -> Result<()> {
    let thread = required(p, "threadId")?;
    let check=api.json(Method::POST,"graphql",Some(&json!({"query":"query($id:ID!){node(id:$id){... on PullRequestReviewThread{pullRequest{id}}}}","variables":{"id":thread}}))).await?;
    if check.get("errors").is_some()
        || check["data"]["node"]["pullRequest"]["id"] != required(item, "node_id")?
    {
        return Err(invalid());
    }
    let (query, variables) = if method == "pullRequests.replyToThread" {
        ("mutation($id:ID!,$body:String!){addPullRequestReviewThreadReply(input:{pullRequestReviewThreadId:$id,body:$body}){comment{id}}}".to_owned(),json!({"id":thread,"body":body(p,false)?}))
    } else {
        let op = if p["resolved"].as_bool().ok_or_else(invalid)? {
            "resolveReviewThread"
        } else {
            "unresolveReviewThread"
        };
        (
            format!("mutation($id:ID!){{{op}(input:{{threadId:$id}}){{thread{{id}}}}}}"),
            json!({"id":thread}),
        )
    };
    let result = api
        .json(
            Method::POST,
            "graphql",
            Some(&json!({"query":query,"variables":variables})),
        )
        .await?;
    if result.get("errors").is_some() || !result["data"].is_object() {
        return Err(unavailable());
    }
    Ok(())
}

async fn action(api: &Api, p: &Value, n: u64, item: &Value) -> Output {
    if p.get("stackNumber").is_some() || p.get("expectedStackHeads").is_some() {
        return Err(invalid());
    }
    let sha = required(&item["head"], "sha")?;
    if optional(p, "expectedHeadSha")?.is_some_and(|s| s != sha) {
        return Err(invalid());
    }
    match required(p, "action")? {
        "merge" => {
            let strategy = optional(p, "mergeMethod")?.unwrap_or("merge");
            if !matches!(strategy, "merge" | "squash" | "rebase") {
                return Err(invalid());
            }
            let r = api
                .json(
                    Method::PUT,
                    &format!("pulls/{n}/merge"),
                    Some(&json!({"sha":sha,"merge_method":strategy})),
                )
                .await?;
            if r["merged"] != true {
                return Err(unavailable());
            }
        }
        "close" | "reopen" => {
            let state = if p["action"] == "close" {
                "closed"
            } else {
                "open"
            };
            api.json(
                Method::PATCH,
                &format!("pulls/{n}"),
                Some(&json!({"state":state})),
            )
            .await?;
        }
        "convert-to-draft" | "ready-for-review" | "update-branch"
            if p["action"] != "update-branch" || optional(p, "updateMethod")? == Some("rebase") =>
        {
            let (operation, extra) = match p["action"].as_str() {
                Some("convert-to-draft") => ("convertPullRequestToDraft", ""),
                Some("ready-for-review") => ("markPullRequestReadyForReview", ""),
                _ => (
                    "updatePullRequestBranch",
                    ",updateMethod:REBASE,expectedHeadOid:$sha",
                ),
            };
            let declaration = if extra.is_empty() {
                ""
            } else {
                ",$sha:GitObjectID!"
            };
            let query = format!(
                "mutation($id:ID!{declaration}){{{operation}(input:{{pullRequestId:$id{extra}}}){{pullRequest{{id}}}}}}"
            );
            let mut variables = json!({"id":required(item,"node_id")?});
            if !extra.is_empty() {
                variables["sha"] = json!(sha);
            }
            let response = api
                .json(
                    Method::POST,
                    "graphql",
                    Some(&json!({"query":query,"variables":variables})),
                )
                .await?;
            if !response["errors"].is_null()
                || response["data"][operation]["pullRequest"]["id"] != item["node_id"]
            {
                return Err(unavailable());
            }
        }
        "update-branch" if optional(p, "updateMethod")?.unwrap_or("merge") == "merge" => {
            api.json(
                Method::PUT,
                &format!("pulls/{n}/update-branch"),
                Some(&json!({"expected_head_sha":sha})),
            )
            .await?;
        }
        _ => return Err(invalid()),
    }
    if p["replyWithSummary"] == true {
        return reads::summary(api, p, &api.item(n, false).await?);
    }
    Ok(Value::Null)
}

pub(super) async fn execute(api: &Api, method: &str, p: &Value, n: u64, item: &Value) -> Output {
    let mut path = format!("issues/{n}");
    let (verb, data) = match method {
        "pullRequests.setFilesViewed" => return activity::mark(api, item, p).await,
        "pullRequests.setReaction" | "issues.react" => return activity::react(api, item, p).await,
        "pullRequests.comment" | "issues.comment" => {
            path.push_str("/comments");
            (Method::POST, json!({"body":body(p,false)?}))
        }
        "issues.setState" => {
            let state = required(p, "state")?.to_ascii_lowercase();
            let changes = match state.as_str() {
                "open" => json!({"state":"open"}),
                "closed" => json!({"state":"closed"}),
                "completed" | "not planned" | "duplicate" => {
                    json!({"state":"closed","state_reason":state.replace(' ',"_")})
                }
                _ => return Err(invalid()),
            };
            (Method::PATCH, changes)
        }
        "issues.update" => (Method::PATCH, update(p, true)?),
        "pullRequests.update" => {
            path = format!("pulls/{n}");
            (Method::PATCH, update(p, false)?)
        }
        "pullRequests.submitReview" => {
            path = format!("pulls/{n}/reviews");
            (Method::POST, review(p, required(&item["head"], "sha")?)?)
        }
        "pullRequests.setLabels" => {
            let labels = names(p, "labels", 1, 25)?;
            path.push_str("/labels");
            if !p["applied"].as_bool().ok_or_else(invalid)? {
                let encoded = labels
                    .iter()
                    .map(|l| {
                        let name = l.as_str().ok_or_else(invalid)?;
                        if matches!(name, "." | "..") {
                            return Err(invalid());
                        }
                        let mut url = reqwest::Url::parse("https://api.github.com/")
                            .map_err(|_| invalid())?;
                        url.path_segments_mut().map_err(|_| invalid())?.push(name);
                        Ok(url.path().to_owned())
                    })
                    .collect::<Result<Vec<_>>>()?;
                for segment in encoded {
                    api.json(Method::DELETE, &format!("{path}{segment}"), None)
                        .await?;
                }
                return Ok(Value::Null);
            }
            (Method::POST, json!({"labels":labels}))
        }
        "pullRequests.requestReviewers" => {
            let mut users = Vec::new();
            let mut teams = Vec::new();
            for reviewer in p["reviewers"]
                .as_array()
                .filter(|v| (1..=25).contains(&v.len()))
                .ok_or_else(invalid)?
            {
                let id = required(reviewer, "id")?;
                match required(reviewer, "kind")? {
                    "user" => users.push(id),
                    "team" => teams.push(id),
                    _ => return Err(invalid()),
                }
            }
            path = format!("pulls/{n}/requested_reviewers");
            (
                if p["requested"].as_bool().ok_or_else(invalid)? {
                    Method::POST
                } else {
                    Method::DELETE
                },
                json!({"reviewers":users,"team_reviewers":teams}),
            )
        }
        "pullRequests.runAction" => return action(api, p, n, item).await,
        "pullRequests.replyToThread" | "pullRequests.setThreadResolution" => {
            thread_mutation(api, method, p, item).await?;
            return Ok(Value::Null);
        }
        "pullRequests.updateComment" => {
            let id = numeric(required(p, "commentId")?)?;
            let (prefix, key) = match required(p, "kind")? {
                "issue-comment" => ("issues", "issue_url"),
                "review-comment" => ("pulls", "pull_request_url"),
                _ => return Err(invalid()),
            };
            path = format!("{prefix}/comments/{id}");
            let comment = api.get(&path).await?;
            if !required(&comment, key)?.eq_ignore_ascii_case(&format!(
                "https://api.github.com/repos/{}/{prefix}/{n}",
                api.repo
            )) {
                return Err(invalid());
            }
            (Method::PATCH, json!({"body":body(p,false)?}))
        }
        _ => return Err(invalid()),
    };
    api.json(verb, &path, Some(&data)).await?;
    Ok(Value::Null)
}
