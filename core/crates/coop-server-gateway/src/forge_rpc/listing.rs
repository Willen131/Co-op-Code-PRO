use super::*;
use std::collections::BTreeSet;

pub(super) struct Project {
    pub id: String,
    pub title: String,
    pub root: String,
}

pub(super) fn projects(db: &SqliteKernel, p: &Value) -> Result<Vec<Project>> {
    let id = optional(p, "projectId")?;
    let array = |key: &str, max: usize| -> Result<Option<&Vec<Value>>> {
        p.get(key)
            .map(|v| {
                v.as_array()
                    .filter(|a| a.len() <= max && a.iter().all(Value::is_string))
                    .ok_or_else(invalid)
            })
            .transpose()
    };
    let ids = array("projectIds", 100)?;
    let exclude = array("excludeProjectIds", 1000)?;
    let values=db.read(|db|{
        let mut stmt=db.prepare("SELECT project_id,title,workspace_root FROM projection_projects
            WHERE archived_at IS NULL AND deleted_at IS NULL AND (?1 IS NULL OR project_id=?1) ORDER BY project_id")?;
        let rows=stmt.query_map([id],|r|Ok(Project{id:r.get(0)?,title:r.get(1)?,root:r.get(2)?}))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }).map_err(|_|unavailable())?;
    Ok(values
        .into_iter()
        .filter(|v| {
            ids.is_none_or(|a| a.iter().any(|s| s == &v.id))
                && !exclude.is_some_and(|a| a.iter().any(|s| s == &v.id))
        })
        .collect())
}

pub(super) fn issue_caps() -> Value {
    json!({"create":false,"edit":true,"comment":true,"labels":true,"assignees":true,
        "reactions":true,"templates":false,"linkedPullRequests":false,"events":false,"search":false})
}

pub(super) fn issue_state(name: &str) -> Value {
    match name {
        "open" => json!({"category":"open","name":"Open"}),
        "completed" => json!({"category":"closed","name":"Completed","closeReason":"completed"}),
        "not_planned" => {
            json!({"category":"closed","name":"Not planned","closeReason":"not-planned"})
        }
        "duplicate" => json!({"category":"closed","name":"Duplicate","closeReason":"duplicate"}),
        _ => json!({"category":"closed","name":"Closed"}),
    }
}

pub(super) fn issue_entry(api: &Api, item: &Value, project: &Project) -> Output {
    let n = number(item, false)?;
    let assignees = rows(&item["assignees"])?
        .iter()
        .map(reads::actor)
        .collect::<Result<Vec<_>>>()?;
    let state = if item["state"] == "closed" {
        item["state_reason"].as_str().unwrap_or("closed")
    } else {
        "open"
    };
    Ok(
        json!({"tracker":"github","host":"github.com","scope":api.repo,"key":n.to_string(),"displayKey":format!("#{n}"),
        "title":required(item,"title")?,"url":required(item,"html_url")?,"author":reads::actor(&item["user"])?,
        "state":issue_state(state),"createdAt":required(item,"created_at")?,"updatedAt":required(item,"updated_at")?,
        "closedAt":item["closed_at"],"assignees":assignees,"labels":rows(&item["labels"])?,
        "commentCount":item["comments"].as_u64().ok_or_else(unavailable)?,"projectId":project.id,"projectTitle":project.title}),
    )
}

fn selected(p: &Value, row: &Value, viewer: &str, issue: bool) -> Result<bool> {
    let state = if issue {
        &row["state"]["category"]
    } else {
        &row["state"]
    };
    if p["state"] != "all" && state != &p["state"] {
        return Ok(false);
    }
    let author = row["author"]["login"].as_str().unwrap_or_default();
    let assigned = |login: &str| {
        row["assignees"].as_array().is_some_and(|a| {
            a.iter().any(|v| {
                v["login"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(login))
            })
        })
    };
    let label = |name: &Value| {
        row["labels"].as_array().is_some_and(|a| {
            a.iter().any(|v| {
                name.as_str().is_some_and(|s| {
                    v["name"]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case(s))
                })
            })
        })
    };
    let matches = match optional(p, "involvement")?.unwrap_or("all") {
        "all" => true,
        "authored" => author.eq_ignore_ascii_case(viewer),
        "assigned" if issue => assigned(viewer),
        "reviewing" if !issue => row["viewerReviewRequested"] == true,
        _ => return Err(invalid()),
    };
    if !matches {
        return Ok(false);
    }
    if let Some(query) = optional(p, "query")? {
        let text = format!(
            "{} #{} {} {}",
            row["title"],
            if issue { &row["key"] } else { &row["number"] },
            author,
            row["headBranch"]
        );
        if !text.to_lowercase().contains(&query.to_lowercase()) {
            return Ok(false);
        }
    }
    let filters = &p["filters"];
    if filters["draft"] == "only" && row["isDraft"] != true
        || filters["draft"] == "hide" && row["isDraft"] == true
    {
        return Ok(false);
    }
    if let Some(name) = optional(filters, "author")? {
        let name = if name.eq_ignore_ascii_case("me") || name.eq_ignore_ascii_case("@me") {
            viewer
        } else {
            name
        };
        if !author.eq_ignore_ascii_case(name) {
            return Ok(false);
        }
    }
    if let Some(name) = optional(p, "assignee")?
        && !assigned(name)
    {
        return Ok(false);
    }
    Ok(p["labels"].as_array().is_none_or(|a| a.iter().all(label))
        && filters["excludedLabels"]
            .as_array()
            .is_none_or(|a| !a.iter().any(label))
        && filters["labels"].as_array().is_none_or(|groups| {
            groups
                .iter()
                .all(|g| g.as_array().is_some_and(|a| a.iter().any(label)))
        }))
}

pub(super) async fn page(
    api: &Api,
    project: &Project,
    p: &Value,
    issue: bool,
    viewer: &str,
    page: u64,
) -> Result<(Vec<Value>, bool)> {
    let state = match required(p, "state")? {
        "merged" if !issue => "closed",
        "all" | "open" | "closed" => required(p, "state")?,
        _ => return Err(invalid()),
    };
    let resource = if issue { "issues" } else { "pulls" };
    let sort = if p["sort"] == "created" {
        "created"
    } else {
        "updated"
    };
    let limit = p
        .get("limit")
        .map(|v| {
            v.as_u64()
                .filter(|n| *n > 0 && *n <= if issue { 200 } else { 500 })
                .ok_or_else(invalid)
        })
        .transpose()?
        .unwrap_or(50)
        .min(100);
    let raw = api
        .get(&format!(
            "{resource}?state={state}&sort={sort}&direction=desc&per_page={limit}&page={page}"
        ))
        .await?;
    let items = rows(&raw)?;
    let mut entries = Vec::new();
    for item in items {
        if issue && item.get("pull_request").is_some() {
            continue;
        }
        let row = if issue {
            issue_entry(api, item, project)?
        } else {
            let mut row = reads::summary(api, &json!({"projectId":project.id}), item)?;
            row["host"] = json!("github.com");
            row["projectTitle"] = json!(project.title);
            row["labels"] = json!(rows(&item["labels"])?);
            row["viewerReviewRequested"] = json!(
                rows(&item["requested_reviewers"])?
                    .iter()
                    .any(|v| v["login"] == viewer)
            );
            row["mergeability"] = json!("unknown");
            for field in ["additions", "deletions"] {
                if !row[field].is_u64() {
                    row[field] = json!(0);
                }
            }
            row
        };
        if selected(p, &row, viewer, issue)? {
            entries.push(row);
        }
    }
    Ok((entries, items.len() == limit as usize))
}

pub(super) async fn list(db: &SqliteKernel, p: &Value, issue: bool) -> Output {
    if p["filters"].get("checks").is_some()
        || p["filters"].get("review").is_some()
        || p["involvement"] == "mentioned"
    {
        return Err(invalid());
    }
    let mut ids = Vec::new();
    let mut summaries = Vec::new();
    let mut entries = Vec::new();
    let mut errors = Vec::new();
    let mut repositories = BTreeSet::new();
    let mut next = json!({});
    let mut viewers = json!({});
    let cursors = p
        .get("cursors")
        .map(|v| v.as_object().ok_or_else(invalid))
        .transpose()?;
    for project in projects(db, p)? {
        let Ok(remote) = remote_ref(&project.root).await else {
            continue;
        };
        if optional(p, "host")?.is_some_and(|h| !remote.host.eq_ignore_ascii_case(h)) {
            continue;
        }
        let repo = format!("{}/{}", remote.owner, remote.repo).to_ascii_lowercase();
        if !repositories.insert((remote.host.clone(), repo.clone())) {
            continue;
        }
        if remote.forge_kind != "github" || remote.host != "github.com" {
            if issue || cursors.is_some() {
                continue;
            }
            let result = Box::pin(routes::pulls(&remote)).await;
            summaries.push(json!({"kind":remote.forge_kind,"host":remote.host,"projectCount":1,
                "projectIds":[project.id],"configured":result.is_ok(),"detail":null,"searchesOnHost":false}));
            match result {
                Ok(pulls) => {
                    for pull in pulls {
                        let row = routes::entry(&project, &remote, &pull);
                        if selected(p, &row, "", false)? {
                            entries.push(row);
                        }
                    }
                }
                Err(_) => errors.push(json!({"projectId":project.id,"projectTitle":project.title,
                    "message":"Pull request listing unavailable."})),
            }
            continue;
        }
        ids.push(project.id.clone());
        let key = format!("github.com/{repo}");
        let current = if let Some(map) = cursors {
            let Some(value) = map.get(&key) else { continue };
            numeric(value.as_str().ok_or_else(invalid)?)?
        } else {
            1
        };
        let result = async {
            let api = Api::open(repo).await?;
            let viewer = api.identity().await?;
            let login = required(&viewer, "viewer")?;
            viewers["github.com"] = json!(login);
            page(&api, &project, p, issue, login, current).await
        }
        .await;
        match result{
            Ok((mut values,more))=>{
                entries.append(&mut values);
                if more{next[key]=json!((current+1).to_string());}
            }
            Err(GatewayError::BadRequest{reason})=>return Err(GatewayError::BadRequest{reason}),
            Err(_)=>errors.push(json!({"projectId":project.id,"projectTitle":project.title,"message":"GitHub listing unavailable."}))
        }
    }
    let sort = if p["sort"] == "created" {
        "createdAt"
    } else {
        "updatedAt"
    };
    entries.sort_by(|a, b| b[sort].as_str().cmp(&a[sort].as_str()));
    let mut result =
        json!({"entries":entries,"viewers":viewers,"errors":errors,"nextCursors":next});
    if !ids.is_empty() {
        let configured = viewers["github.com"].is_string();
        let detail = (!configured && !errors.is_empty())
            .then_some("GitHub credentials or remote unavailable.");
        summaries.push(if issue{json!({"tracker":"github","host":"github.com","projectCount":ids.len(),"configured":configured,"detail":detail,"capabilities":issue_caps()})}
        else{json!({"kind":"github","host":"github.com","projectCount":ids.len(),"projectIds":ids,"configured":configured,"detail":detail,"searchesOnHost":false})});
    }
    if issue {
        result["trackers"] = json!(summaries);
    } else {
        result["providers"] = json!(summaries);
        result["truncated"] = json!(next != json!({}));
    }
    Ok(result)
}
