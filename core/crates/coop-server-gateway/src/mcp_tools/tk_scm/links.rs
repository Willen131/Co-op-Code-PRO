use super::*;
use crate::random_hex;

fn selected(states: &Value, state: &Value) -> bool {
    states
        .as_array()
        .is_none_or(|a| a.is_empty() || a.contains(state))
}

pub(super) fn list(data: &Value, name: &str, args: &Value) -> ResultValue {
    if name == "list_thread_issues" {
        let issues: Vec<_> = data["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| {
                api::fields(
                    v,
                    &[
                        "projectId",
                        "tracker",
                        "host",
                        "scope",
                        "key",
                        "url",
                        "source",
                        "displayKey",
                        "title",
                    ],
                )
            })
            .collect();
        return Ok(json!({"issues":issues}));
    }
    let offset = args["cursor"]
        .as_str()
        .map(|s| {
            s.parse::<usize>()
                .map_err(|_| invalid("Invalid link cursor."))
        })
        .transpose()?
        .unwrap_or(0);
    let mut rows = Vec::new();
    let mut chains = Vec::new();
    let mut next = None;
    for pr in data["pullRequests"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| {
            v["source"] != "stack-dismissed" && selected(&args["states"], &v["snapshot"]["state"])
        })
        .skip(offset)
    {
        if rows.len() == 50 {
            next = Some((offset + 50).to_string());
            break;
        }
        let mut item = api::fields(pr, &["host", "repository", "number", "url", "source"]);
        item["watching"] = json!(pr["watch"].is_object());
        let snap = &pr["snapshot"];
        for k in ["state", "title", "headBranch", "baseBranch", "isDraft"] {
            item[k] = snap[k].clone();
        }
        item["stack"] = Value::Null;
        if let Some(layers) = pr["stack"]["layers"].as_array()
            && let Some(index) = layers.iter().position(|l| l["number"] == pr["number"])
        {
            item["stack"] = json!({"kind":"native","position":index+1,"size":layers.len()});
            let chain = json!({"kind":"native","numbers":layers.iter().map(|l|&l["number"]).collect::<Vec<_>>()});
            if !chains.contains(&chain) {
                chains.push(chain)
            }
        }
        rows.push(item);
    }
    Ok(json!({"pullRequests":rows,"chains":chains,"nextCursor":next}))
}

fn change(ctx: &Context, kind: &str, mut fields: Value) -> ResultValue {
    let c = &ctx.caller;
    fields["type"] = json!(kind);
    fields["threadId"] = json!(c.thread);
    fields["commandId"] = json!(format!("mcp:scm:{}", random_hex(16)));
    ctx.shell
        .dispatch_agent_link(
            &fields,
            json!({"run":c.run,"project":c.project,"provider":c.provider,
        "mode":c.mode,"root":c.root}),
        )
        .map_err(|_| invalid("Thread link could not be committed."))
}

pub(super) fn issue(ctx: &Context, n: u64, title: Option<&str>) -> ResultValue {
    let mut result = ctx.identity(n, true);
    let mut fields = result.clone();
    let kind = if let Some(title) = title {
        fields["source"] = json!("agent");
        fields["displayKey"] = json!(format!("#{n}"));
        fields["title"] = json!(title);
        "thread.issue.link"
    } else {
        "thread.issue.unlink"
    };
    let before = change(ctx, kind, fields)?;
    let exists = before["issues"].as_array().is_some_and(|rows| {
        rows.iter().any(|v| {
            v["tracker"] == "github"
                && v["host"] == HOST
                && v["key"] == n
                && v["scope"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&ctx.repo))
        })
    });
    result[if title.is_some() {
        "alreadyLinked"
    } else {
        "wasLinked"
    }] = json!(exists);
    Ok(result)
}

fn own(row: &Value, repo: &str) -> bool {
    row["host"] == HOST
        && row["source"] != "stack-dismissed"
        && row["repository"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(repo))
}

fn previous<'a>(before: &'a Value, repo: &str, n: u64) -> Option<&'a Value> {
    before["pullRequests"]
        .as_array()?
        .iter()
        .find(|v| own(v, repo) && v["number"] == n)
}

pub(super) fn single(ctx: &Context, n: u64, source: &str) -> ResultValue {
    let mut id = ctx.identity(n, false);
    let mut fields = id.clone();
    fields["source"] = json!(source);
    let before = change(ctx, "thread.pull-request.link", fields)?;
    id["alreadyLinked"] = json!(previous(&before, &ctx.repo, n).is_some());
    Ok(id)
}

fn watch(ctx: &Context, args: &Value, watching: bool) -> ResultValue {
    let n = ctx.number(args, false)?;
    let mut result = ctx.identity(n, false);
    let mut fields = result.clone();
    fields["watching"] = json!(watching);
    if watching {
        fields["link"] = json!({"source":"agent","url":result["url"]});
        if let Some(until) = args.get("until") {
            fields["until"] = until.clone();
        }
    }
    let before = change(ctx, "thread.pull-request.watch", fields)?;
    result["wasWatching"] =
        json!(previous(&before, &ctx.repo, n).is_some_and(|v| v["watch"].is_object()));
    result["watching"] = json!(watching);
    Ok(result)
}

fn unlink(ctx: &Context, n: u64) -> ResultValue {
    let before = change(ctx, "thread.pull-request.unlink", ctx.identity(n, false))?;
    Ok(
        json!({"host":HOST,"repository":ctx.repo,"number":n,"wasLinked":previous(&before,&ctx.repo,n).is_some()}),
    )
}

pub(super) fn pulls(ctx: &Context, name: &str, args: &Value) -> ResultValue {
    let repo = &ctx.repo;
    match name {
        "watch_pull_request" | "unwatch_pull_request" => {
            watch(ctx, args, name == "watch_pull_request")
        }
        "link_pull_request" => single(ctx, ctx.number(args, false)?, "agent"),
        "unlink_pull_request" => unlink(ctx, ctx.number(args, false)?),
        "link_pull_requests" => {
            let (mut added, mut existing, mut bad) = (Vec::new(), Vec::new(), Vec::new());
            let urls = api::rows(&args["urls"])?;
            if !(1..=100).contains(&urls.len()) {
                return Err(denied());
            }
            for url in urls {
                match from_url(repo, url.as_str().ok_or_else(denied)?, false) {
                    Ok(n) if !added.contains(&n) && !existing.contains(&n) => {
                        if single(ctx, n, "agent")?["alreadyLinked"] == true {
                            existing.push(n);
                        } else {
                            added.push(n);
                        }
                    }
                    Err(_) => bad.push(url.clone()),
                    _ => {}
                }
            }
            let group = |numbers: &[u64]| {
                if numbers.is_empty() {
                    json!([])
                } else {
                    json!([{"host":HOST,"repository":repo,"numbers":numbers}])
                }
            };
            let mut out = json!({"linked":group(&added),"alreadyLinked":group(&existing),"linkedCount":added.len()});
            if !bad.is_empty() {
                out["invalidUrls"] = json!(bad);
            }
            Ok(out)
        }
        "unlink_pull_requests" => {
            let states = &args["states"];
            if !states.as_array().is_some_and(|a| !a.is_empty()) {
                return Err(denied());
            }
            let data = ctx
                .db
                .read(|db| Ok(lookup(db, &ctx.caller.thread, &ctx.caller.provider)?.1))
                .map_err(|_| denied())?;
            let rows = data["pullRequests"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut groups = Vec::new();
            let mut count = 0;
            for state in ["open", "closed", "merged"] {
                if !selected(states, &json!(state)) {
                    continue;
                }
                let mut numbers = Vec::new();
                for row in rows
                    .iter()
                    .filter(|v| own(v, repo) && v["snapshot"]["state"] == state)
                {
                    let n = row["number"].as_u64().ok_or_else(denied)?;
                    if unlink(ctx, n)?["wasLinked"] == true {
                        numbers.push(n);
                    }
                }
                if !numbers.is_empty() {
                    count += numbers.len();
                    groups.push(
                        json!({"host":HOST,"repository":repo,"state":state,"numbers":numbers}),
                    );
                }
            }
            Ok(
                json!({"unlinked":groups,"unlinkedCount":count,"remaining":rows.iter().filter(|v|v["source"]!="stack-dismissed").count().saturating_sub(count)}),
            )
        }
        _ => Err(denied()),
    }
}
