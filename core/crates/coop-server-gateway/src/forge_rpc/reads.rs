use super::*;

pub(super) fn actor(v: &Value) -> Result<Value> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    Ok(
        json!({"login":required(v,"login")?,"name":v["name"],"avatarUrl":v["avatar_url"],"isBot":v["type"]=="Bot"}),
    )
}

pub(super) fn summary(api: &Api, p: &Value, item: &Value) -> Output {
    let state = if item["merged"] == true || item["merged_at"].is_string() {
        "merged"
    } else {
        required(item, "state")?
    };
    if !matches!(state, "open" | "closed" | "merged") {
        return Err(unavailable());
    }
    let mut value = json!({"provider":"github","projectId":p["projectId"],"repository":api.repo,"number":item["number"],
        "title":required(item,"title")?,"url":item["html_url"],"state":state,"isDraft":item["draft"]==true,
        "headBranch":required(&item["head"],"ref")?,"baseBranch":required(&item["base"],"ref")?,
        "author":actor(&item["user"])?,"closedAt":item["closed_at"],"mergedAt":item["merged_at"],
        "createdAt":required(item,"created_at")?,"updatedAt":required(item,"updated_at")?});
    for (key, name) in [
        ("additions", "additions"),
        ("deletions", "deletions"),
        ("changed_files", "changedFiles"),
    ] {
        if item[key].is_u64() {
            value[name] = item[key].clone();
        }
    }
    if item["head"]["sha"].is_string() {
        value["headSha"] = item["head"]["sha"].clone();
    }
    Ok(value)
}

pub(super) fn linked(db: &SqliteKernel, p: &Value, issue: bool) -> Output {
    let host = optional(p, "host")?.unwrap_or("github.com");
    let (key, scope, tracker) = if issue {
        (
            required(p, "key")?.to_string(),
            required(p, "scope")?,
            required(p, "tracker")?,
        )
    } else {
        required(p, "projectId")?;
        (
            number(p, false)?.to_string(),
            required(p, "repository")?,
            "",
        )
    };
    let sql = if issue {
        "EXISTS(SELECT 1 FROM json_each(t.payload_json,'$.issues') l WHERE json_extract(l.value,'$.tracker')=?4
          AND json_extract(l.value,'$.host')=?1 COLLATE NOCASE AND json_extract(l.value,'$.scope')=?2 COLLATE NOCASE
          AND json_extract(l.value,'$.key')=?3)"
    } else {
        "EXISTS(SELECT 1 FROM json_each(t.payload_json,'$.pullRequests') l WHERE json_extract(l.value,'$.source')!='stack-dismissed'
          AND json_extract(l.value,'$.host')=?1 COLLATE NOCASE AND json_extract(l.value,'$.repository')=?2 COLLATE NOCASE
          AND json_extract(l.value,'$.number')=CAST(?3 AS INTEGER)) AND ?4=''"
    };
    let query=format!("SELECT t.thread_id,t.project_id,t.title,t.archived_at,json_extract(t.payload_json,'$.settledAt') IS NOT NULL
        FROM orchestration_v2_projection_threads t WHERE t.deleted_at IS NULL AND {sql} ORDER BY t.updated_at DESC,t.thread_id");
    let threads=db.read(|db|{
        let mut stmt=db.prepare(&query)?;
        let rows=stmt.query_map((host,scope,key,tracker),|r|Ok(json!({"id":r.get::<_,String>(0)?,"projectId":r.get::<_,String>(1)?,
            "title":r.get::<_,String>(2)?,"archivedAt":r.get::<_,Option<String>>(3)?,"settled":r.get::<_,bool>(4)?})))?;
        Ok(rows.collect::<rusqlite::Result<Vec<Value>>>()?)
    }).map_err(|_|unavailable())?;
    Ok(json!({"threads":threads}))
}

pub(super) async fn candidates(api: &Api, p: &Value, pr: Option<&Value>, method: &str) -> Output {
    let mut labels = Vec::new();
    let mut people = Vec::new();
    let mut truncated = false;
    if method != "pullRequests.reviewerCandidates" {
        let data = api.get("labels?per_page=100").await?;
        let values = rows(&data)?;
        truncated |= values.len() == 100;
        for row in values {
            let name = required(row, "name")?;
            let mut entry =
                json!({"name":name,"color":row["color"],"description":row["description"]});
            if let Some(pr) = pr {
                entry["isApplied"] = json!(rows(&pr["labels"])?.iter().any(|v| v["name"] == name));
            }
            labels.push(entry);
        }
    }
    if method != "pullRequests.labelCandidates" {
        let query = optional(p, "query")?.unwrap_or_default().to_lowercase();
        let data = api.get("assignees?per_page=100").await?;
        let values = rows(&data)?;
        truncated |= values.len() == 100;
        for row in values {
            let name = required(row, "login")?;
            if !name.to_lowercase().contains(&query) {
                continue;
            }
            let mut entry = actor(row)?;
            entry["id"] = json!(name);
            if let Some(pr) = pr {
                if pr["user"]["login"] == name {
                    continue;
                }
                entry["kind"] = json!("user");
                entry["isRequested"] = json!(
                    rows(&pr["requested_reviewers"])?
                        .iter()
                        .any(|v| v["login"] == name)
                );
            }
            people.push(entry);
        }
    }
    Ok(match method {
        "issues.candidates" => json!({"labels":labels,"assignees":people,"truncated":truncated}),
        "pullRequests.labelCandidates" => json!({"candidates":labels,"truncated":truncated}),
        _ => json!({"candidates":people,"truncated":truncated}),
    })
}

pub(super) async fn execute(api: &Api, method: &str, p: &Value, n: u64, item: &Value) -> Output {
    match method {
        "pullRequests.summary" | "pullRequests.preview" => summary(api, p, item),
        "pullRequests.stack" => stats::stack(api, n).await,
        "pullRequests.changeBreakdown" => stats::breakdown(api, n, item).await,
        "pullRequests.threadComments" => detail::thread(api, p, item).await,
        "pullRequests.activity" => detail::activity_view(api, item).await,
        "pullRequests.checks" => activity::checks(api, item).await,
        "pullRequests.filesViewed" => activity::viewed(api, item).await,
        "pullRequests.diffFileContents" => diff::contents(api, n, p, item).await,
        "pullRequests.labelCandidates" | "pullRequests.reviewerCandidates" => {
            candidates(api, p, Some(item), method).await
        }
        "issues.comments" => {
            let page = numeric(required(p, "cursor")?)?;
            let result = api
                .get(&format!("issues/{n}/comments?per_page=50&page={page}"))
                .await?;
            let mut comments = Vec::new();
            for row in rows(&result)? {
                comments.push(json!({"id":row["id"].as_u64().ok_or_else(unavailable)?.to_string(),"author":actor(&row["user"])?,
                    "body":row["body"].as_str().unwrap_or_default(),"createdAt":required(row,"created_at")?,"url":row["html_url"]}));
            }
            let next = (comments.len() == 50).then(|| (page + 1).to_string());
            Ok(json!({"comments":comments,"nextCursor":next}))
        }
        _ => Err(invalid()),
    }
}
