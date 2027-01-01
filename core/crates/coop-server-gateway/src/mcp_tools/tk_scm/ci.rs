use super::*;
use api::{Api, rows};
use reqwest::Method;

pub(super) fn status(raw: &Value) -> &'static str {
    match raw["conclusion"].as_str() {
        Some("success") => "success",
        Some("failure" | "timed_out" | "startup_failure" | "stale") => "failure",
        Some("action_required") => "action-required",
        Some("cancelled") => "cancelled",
        Some("neutral") => "neutral",
        Some("skipped") => "skipped",
        _ => "pending",
    }
}

pub(super) async fn checks(api: &Api<'_>, sha: &str) -> Result<Vec<Value>> {
    let mut checks = Vec::new();
    for page in 1..=5 {
        let response = api
            .get(&format!(
                "commits/{sha}/check-runs?per_page=100&page={page}"
            ))
            .await?;
        let runs = rows(&response["check_runs"])?;
        for run in runs {
            if run["head_sha"] != sha {
                return Err(denied());
            }
            checks.push(json!({"name":run["name"],"url":run["html_url"],"description":run["output"]["title"],"status":status(run)}));
        }
        if runs.len() < 100
            || response["total_count"]
                .as_u64()
                .is_some_and(|v| v <= checks.len() as u64)
        {
            return Ok(checks);
        }
    }
    Err(invalid("Too many checks to return a complete result."))
}

pub(super) fn job_id(repo: &str, url: &str) -> Option<u64> {
    let path = url
        .split(['?', '#'])
        .next()?
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let parts = path
        .strip_prefix(&format!("https://{HOST}/{repo}/"))?
        .split('/')
        .collect::<Vec<_>>();
    match parts.as_slice() {
        ["runs", job] => job.parse::<u64>().ok().filter(|j| *j > 0),
        ["actions", "runs", run, "job" | "jobs", job] if run.parse::<u64>().is_ok() => {
            job.parse::<u64>().ok().filter(|j| *j > 0)
        }
        _ => None,
    }
}

pub(super) fn tail(log: &str, count: usize) -> (String, bool) {
    let mut lines = log.lines().rev();
    let mut kept = Vec::new();
    let mut remaining = 64 * 1024;
    for line in lines.by_ref().take(count) {
        if line.len() >= remaining {
            let mut offset = line.len() - (remaining - 1);
            while !line.is_char_boundary(offset) {
                offset += 1
            }
            kept.push(&line[offset..]);
            kept.reverse();
            return (kept.join("\n"), true);
        }
        remaining -= line.len() + 1;
        kept.push(line);
        if remaining == 0 {
            break;
        }
    }
    kept.reverse();
    (kept.join("\n"), lines.next().is_some())
}

pub(super) async fn execute(api: &Api<'_>, sha: &str, name: &str, args: &Value) -> ResultValue {
    let named = args["check"].as_str().map(str::trim);
    if args.get("offset").is_some() && (named.is_none() || args.get("tailLines").is_some()) {
        return Err(invalid("Use offset with one named check and no tailLines."));
    }
    let selected: Vec<_> = checks(api, sha)
        .await?
        .into_iter()
        .filter(|c| match named {
            Some(want) => c["name"]
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case(want)),
            None => matches!(c["status"].as_str(), Some("failure" | "cancelled")),
        })
        .collect();
    if named.is_some() && selected.is_empty() {
        return Err(invalid("No matching check on the PR head."));
    }
    let mut results = Vec::new();
    for (index, check) in selected.iter().enumerate() {
        let mut item = if name == "ci_logs" {
            json!({"name":check["name"],"url":check["url"],"log":null,"truncated":false,"detail":null})
        } else {
            json!({"name":check["name"],"rerun":false,"detail":null})
        };
        let id = check["url"]
            .as_str()
            .and_then(|url| job_id(&api.ctx.repo, url));
        if name == "ci_logs" && index >= 5 {
            item["detail"] = json!("Request this check by name.");
        } else if let Some(job) = id {
            let path = format!("actions/jobs/{job}");
            let info = api.get(&path).await;
            if !info
                .is_ok_and(|v| v["id"] == job && v["head_sha"] == sha && v["name"] == check["name"])
            {
                item["detail"] = json!("Could not verify this job against the PR head.");
            } else if name == "ci_logs" {
                if let Ok(log) = api.log(job).await {
                    item["totalBytes"] = json!(log.len());
                    if let Some(offset) = args["offset"].as_u64() {
                        let start = offset as usize;
                        let end = log.floor_char_boundary(start.saturating_add(16_000));
                        let page = log.get(start..end).ok_or_else(|| invalid("Invalid log offset."))?;
                        item["log"] = json!(page);
                        item["truncated"] = json!(end < log.len());
                        item["nextOffset"] = json!((end < log.len()).then_some(end));
                    } else {
                        let (excerpt, truncated) =
                            tail(&log, args["tailLines"].as_u64().unwrap_or(200) as usize);
                        item["log"] = json!(excerpt);
                        item["truncated"] = json!(truncated);
                        item["nextOffset"] = json!(truncated.then_some(0));
                    }
                } else {
                    item["detail"] = json!("Job log unavailable.")
                }
            } else if api
                .json(Method::POST, &format!("{path}/rerun"), None)
                .await
                .is_ok()
            {
                item["rerun"] = json!(true);
            } else {
                item["detail"] = json!("Job rerun failed.")
            }
        } else {
            item["detail"] = json!("Not a GitHub Actions job.")
        }
        results.push(item);
    }
    Ok(Value::Array(results))
}
