use super::*;
use regex::RegexSet;
use std::collections::BTreeSet;

pub(super) async fn breakdown(api: &Api, n: u64, item: &Value) -> Output {
    let files = api.get(&format!("pulls/{n}/files?per_page=100")).await?;
    let rows = rows(&files)?;
    if item["changed_files"] != rows.len() {
        return Ok(Value::Null);
    }
    let patterns=RegexSet::new([
        r"(?i)(^|/)(__generated__|_generated|generated)/|(^|/)(bun\.lockb?|cargo\.lock|composer\.lock|deno\.lock|flake\.lock|gemfile\.lock|go\.sum|gradle\.lockfile|mix\.lock|npm-shrinkwrap\.json|package-lock\.json|packages\.lock\.json|pipfile\.lock|pnpm-lock\.yaml|podfile\.lock|poetry\.lock|pubspec\.lock|uv\.lock|yarn\.lock)$|(\.generated\.|\.gen\.|\.g\.dart$|\.pb\.go$|_pb2(_grpc)?\.py$|\.pb\.(cc|h)$|\.min\.(js|css)$|\.(js|css)\.map$)",
        r"(?i:(^|/)(__fixtures__|__mocks__|__snapshots__|fakes|fixtures?|mocks?|stubs|testdata)/)|\.snap$|\.(mocks?|fixtures?|stubs?|fakes?)\.[^./]+$|(^|/)(mocks?|fixtures?|stubs?|fakes?)([-_.A-Z]|$)",
        r"(?i:(^|/)(__tests?__|cypress|e2e|evals|specs?|tests?)/|\.(test|spec|e2e|eval|stories)\.[^./]+$|_(test|spec)\.[^./]+$|(^|/)test_.+\.py$|(^|/)conftest\.py$|(^|/)(vitest|jest)\.setup\.[^./]+$)|(Tests?|Spec)\.(java|kt|kts|scala|groovy|cs|php|swift|m)$",
        r"(?i)(^|/)(requirements[^/]*|constraints[^/]*|CMakeLists|robots|llms)\.txt$",
        r"(?i)\.(md|mdx|markdown|rst|adoc|txt)$"
    ]).map_err(|_|unavailable())?;
    let mut result = json!({});
    for kind in ["generated", "mocks", "tests", "code", "docs"] {
        result[kind] = json!({"additions":0,"deletions":0});
    }
    for row in rows {
        let path = required(row, "filename")?.replace('\\', "/");
        let kind = match patterns.matches(&path).iter().next() {
            Some(0) => "generated",
            Some(1) => "mocks",
            Some(2) => "tests",
            Some(4) => "docs",
            _ => "code",
        };
        for key in ["additions", "deletions"] {
            let Some(n) = row[key].as_u64() else {
                return Ok(Value::Null);
            };
            result[kind][key] = json!(
                result[kind][key]
                    .as_u64()
                    .unwrap_or_default()
                    .checked_add(n)
                    .ok_or_else(unavailable)?
            );
        }
    }
    Ok(result)
}

pub(super) async fn stack(api: &Api, n: u64) -> Output {
    let data = api.get(&format!("stacks?pull_request={n}")).await?;
    let Some(first) = rows(&data)?.first() else {
        return Ok(Value::Null);
    };
    let id = number(first, false)?;
    let stack = api.get(&format!("stacks/{id}")).await?;
    if number(&stack, false)? != id {
        return Err(unavailable());
    }
    let mut layers = Vec::new();
    for row in rows(&stack["pull_requests"])? {
        let state = if row["merged_at"].is_string() {
            "merged"
        } else {
            required(row, "state")?
        };
        let mut entry = json!({"number":number(row,false)?,"headBranch":required(&row["head"],"ref")?,"state":state});
        if let Some(v) = row["title"].as_str() {
            entry["title"] = json!(v);
        }
        if let Some(v) = row["draft"].as_bool() {
            entry["isDraft"] = json!(v);
        }
        if let Some(v) = row["head"]["sha"].as_str() {
            entry["headSha"] = json!(v);
        }
        layers.push(entry);
    }
    if !layers.iter().any(|row| row["number"] == n) {
        return Err(unavailable());
    }
    let base = stack["base"]
        .as_str()
        .or_else(|| stack["base"]["ref"].as_str())
        .ok_or_else(unavailable)?;
    let url = stack["html_url"]
        .as_str()
        .or_else(|| stack["url"].as_str())
        .ok_or_else(unavailable)?;
    let key = stack["id"]
        .as_u64()
        .map(|v| v.to_string())
        .or_else(|| stack["node_id"].as_str().map(str::to_owned))
        .unwrap_or_else(|| id.to_string());
    Ok(json!({"id":key,"number":id,"url":url,"base":base,"layers":layers}))
}

pub(super) async fn filters(db: &SqliteKernel, p: &Value) -> Output {
    let kind = required(p, "kind")?;
    let path = match kind {
        "labels" => "labels?per_page=100",
        "authors" => "contributors?per_page=100",
        "references" => "issues?state=all&per_page=100",
        _ => return Err(invalid()),
    };
    if p.get("sigil").is_some_and(|v| v != "#") {
        return Err(invalid());
    }
    let query = optional(p, "query")?.unwrap_or_default().to_lowercase();
    let mut output = json!({"authors":[],"labels":[],"references":[],"truncated":false});
    let mut results = Vec::new();
    let mut seen = BTreeSet::new();
    let mut projects = BTreeSet::new();
    for project in listing::projects(db, p)? {
        let Ok(repo) = origin(&project.root).await else {
            continue;
        };
        if !projects.insert(repo.clone()) {
            continue;
        }
        let api = Api::open(repo).await?;
        let data = api.get(path).await?;
        let items = rows(&data)?;
        if items.len() == 100 {
            output["truncated"] = json!(true);
        }
        for item in items {
            let (key, result) = match kind {
                "authors" => (required(item, "login")?.to_owned(), reads::actor(item)?),
                "labels" => (
                    required(item, "name")?.to_owned(),
                    json!({"name":item["name"],"color":item["color"],"description":item["description"]}),
                ),
                _ => {
                    let n = number(item, false)?;
                    let reference = format!("{}#{n}", api.repo);
                    let state = if item["pull_request"]["merged_at"].is_string() {
                        "merged"
                    } else {
                        required(item, "state")?
                    };
                    let entry = json!({"reference":reference,"kind":if item["pull_request"].is_object(){"change-request"}else{"issue"},
                        "number":n,"title":required(item,"title")?,"state":state});
                    (reference, entry)
                }
            };
            if (key.to_lowercase().contains(&query)
                || result["title"]
                    .as_str()
                    .is_some_and(|s| s.to_lowercase().contains(&query)))
                && seen.insert(key.to_lowercase())
            {
                results.push(result);
            }
        }
    }
    output[kind] = json!(results);
    Ok(output)
}
