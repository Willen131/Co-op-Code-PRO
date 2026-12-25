//! Thread-owned SCM tools. A tool argument can narrow the project origin, never replace it.
use super::{ResultValue, Services, denied, invalid};
use coop_mcp::{McpCapability, McpError, McpInvocationScope};
use coop_scm::{ForgeDriver, github::GitHubForgeDriver};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use std::sync::Arc;

mod api;
mod ci;
pub(crate) mod guides;
mod issues;
mod links;
mod pulls;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, McpError>;
#[derive(Default, Clone)]
pub(super) struct Guides {
    runs: Arc<parking_lot::Mutex<std::collections::HashMap<(String, u64), Value>>>,
}
const HOST: &str = "github.com";
const LOCAL_PRS: &[&str] = &[
    "link_pull_request",
    "link_pull_requests",
    "unlink_pull_request",
    "unlink_pull_requests",
    "list_thread_pull_requests",
    "watch_pull_request",
    "unwatch_pull_request",
];
const ISSUES: &[&str] = &[
    "list_issues",
    "read_issue",
    "create_issue",
    "comment_on_issue",
    "set_issue_state",
    "link_issue",
    "unlink_issue",
    "list_thread_issues",
];
const PRS: &[&str] = &[
    "pull_request_list",
    "pull_request_read",
    "pull_request_create",
    "pull_request_update",
    "pull_request_respond",
    "pull_request_review",
    "pull_request_merge",
    "ci_logs",
    "ci_rerun",
    "read_pull_request_guide",
    "write_pull_request_guides",
];

pub(super) fn register(services: &Arc<Services>, install: &impl Fn(&str, Value, &[&str])) {
    if services.shell.is_none() || services.dispatcher.projects().is_none() {
        return;
    }
    let id = json!({"type":"string","minLength":1,"maxLength":1024});
    let number = json!({"type":"integer","minimum":1,"maximum":2147483647});
    let body = json!({"type":"string","maxLength":65536});
    let text = json!({"type":"string","minLength":1,"maxLength":65536});
    let states =
        json!({"type":"array","items":{"type":"string","enum":["open","closed","merged"]}});
    let state = json!({"type":"string","enum":["open","closed"]});
    let boolean = json!({"type":"boolean"});
    let add = |name: &str, mut props: Value, extra: Value, req: &[&str]| {
        if let (Some(map), Some(fields)) = (props.as_object_mut(), extra.as_object()) {
            map.extend(fields.clone());
        }
        props["environmentId"] = json!({"type":"string","const":services.env});
        install(name, props, req);
    };
    let target = json!({"url":id,"repository":id,"number":number,"host":id});
    for name in [
        "link_pull_request",
        "unlink_pull_request",
        "unwatch_pull_request",
    ] {
        add(name, target.clone(), json!({"threadId":id}), &[]);
    }
    add(
        "watch_pull_request",
        target.clone(),
        json!({"threadId":id,"until":{"type":"string","enum":["merged","checks"]}}),
        &[],
    );
    add(
        "write_pull_request_guides",
        json!({}),
        json!({"pullRequests":{"type":"array","minItems":1,"maxItems":20,
        "items":{"type":"object","properties":target,"additionalProperties":false}}}),
        &["pullRequests"],
    );
    add("read_pull_request_guide", target, json!({}), &[]);
    add(
        "link_pull_requests",
        json!({"threadId":id}),
        json!({"urls":{"type":"array","items":id,"minItems":1,"maxItems":100}}),
        &["urls"],
    );
    add(
        "unlink_pull_requests",
        json!({"threadId":id}),
        json!({"states":{"type":"array","items":states["items"],"minItems":1}}),
        &["states"],
    );
    add(
        "list_thread_pull_requests",
        json!({"threadId":id}),
        json!({"states":states,"cursor":id}),
        &[],
    );
    add("list_thread_issues", json!({"threadId":id}), json!({}), &[]);
    let list = json!({"query":{"type":"string","minLength":1,"maxLength":200},"limit":{"type":"integer","minimum":1,"maximum":100}});
    add(
        "list_issues",
        list.clone(),
        json!({"projectId":id,"state":{"type":"string","enum":["all","open","closed"]},"cursors":{"type":"object","additionalProperties":id}}),
        &[],
    );
    add(
        "pull_request_list",
        list,
        json!({"state":{"type":"string","enum":["all","open","closed","merged"]},"involvement":{"type":"string","enum":["all","reviewing","authored"]},"cursor":id}),
        &[],
    );
    let issue = json!({"projectId":id,"url":id,"key":id});
    add("read_issue", issue.clone(), json!({}), &[]);
    for name in ["link_issue", "unlink_issue"] {
        add(name, issue.clone(), json!({"threadId":id}), &[]);
    }
    add(
        "comment_on_issue",
        issue.clone(),
        json!({"body":text}),
        &["body"],
    );
    add("set_issue_state", issue, json!({"state":id}), &["state"]);
    add(
        "create_issue",
        json!({"projectId":id}),
        json!({"title":id,"body":body,"labels":{"type":"array","maxItems":50,"items":id},"assignees":{"type":"array","maxItems":25,"items":id}}),
        &["title"],
    );
    let pr = json!({"repository":id,"number":number});
    add(
        "pull_request_read",
        pr.clone(),
        json!({"sections":{"type":"array","items":{"type":"string","enum":["summary","checks","diff","conversation"]}},"includeResolved":boolean,"cursor":id}),
        &[],
    );
    add(
        "pull_request_create",
        json!({}),
        json!({"title":id,"body":body,"base":id,"draft":boolean}),
        &["title", "body"],
    );
    let update_names = json!({"type":"array","items":id,"minItems":1,"maxItems":25});
    add(
        "pull_request_update",
        pr.clone(),
        json!({"title":id,"body":body,"state":state,"ready":boolean,"addLabels":update_names,"removeLabels":update_names,"requestReviewers":update_names}),
        &[],
    );
    add(
        "pull_request_respond",
        pr.clone(),
        json!({"body":text,"reviewThreadId":id,"resolved":boolean}),
        &[],
    );
    add(
        "pull_request_review",
        pr.clone(),
        json!({"verdict":{"type":"string","enum":["approve","request-changes","comment"]},"body":body,
        "comments":{"type":"array","maxItems":50,"items":{"type":"object","additionalProperties":false,"required":["path","line","body"],"properties":{"path":id,"line":number,"startLine":number,"side":{"type":"string","enum":["old","new"]},"body":text}}}}),
        &["verdict"],
    );
    add(
        "pull_request_merge",
        pr.clone(),
        json!({"expectedHeadSha":id,"method":{"type":"string","enum":["merge","squash","rebase"]}}),
        &["expectedHeadSha"],
    );
    add(
        "ci_logs",
        pr.clone(),
        json!({"check":id,"tailLines":{"type":"integer","minimum":1,"maximum":2000}}),
        &[],
    );
    add("ci_rerun", pr, json!({"check":id}), &[]);
}

pub(super) async fn call(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> Option<ResultValue> {
    if !LOCAL_PRS.contains(&name) && !ISSUES.contains(&name) && !PRS.contains(&name) {
        return None;
    }
    Some(execute(services, scope, name, args).await)
}

#[derive(Clone, Debug, PartialEq)]
struct Caller {
    thread: String,
    provider: String,
    run: String,
    project: String,
    root: String,
    branch: Option<String>,
    mode: String,
    interaction: String,
}

fn lookup(
    db: &rusqlite::Connection,
    thread: &str,
    provider: &str,
) -> rusqlite::Result<(Caller, Value)> {
    db.query_row("SELECT t.project_id,p.workspace_root,t.payload_json,r.run_id,t.runtime_mode,t.interaction_mode
        FROM orchestration_v2_projection_threads t JOIN projection_projects p ON t.project_id=p.project_id
        JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id
        WHERE t.thread_id=?1 AND COALESCE(t.provider_instance_id,json_extract(t.payload_json,'$.providerInstanceId'),t.default_provider)=?2
          AND COALESCE(r.provider_instance_id,r.provider)=?2 AND r.completed_at IS NULL
          AND r.status IN ('preparing','starting','running','waiting')
          AND t.deleted_at IS NULL AND t.archived_at IS NULL AND p.deleted_at IS NULL AND p.archived_at IS NULL
        ORDER BY r.ordinal DESC LIMIT 1",(thread,provider),|r|{
        let data:Value=serde_json::from_str(&r.get::<_,String>(2)?).map_err(|_|rusqlite::Error::InvalidQuery)?;
        Ok((Caller{thread:thread.into(),provider:provider.into(),project:r.get(0)?,root:r.get(1)?,run:r.get(3)?,
            mode:r.get(4)?,interaction:r.get(5)?,branch:data["branch"].as_str().map(str::to_owned)},data))
    })
}

#[derive(Clone)]
struct Context {
    shell: Arc<crate::ws_rpc_shell_store::ShellStore>,
    db: Arc<SqliteKernel>,
    caller: Caller,
    repo: String,
}

fn bound(args: &Value, key: &str, expected: &str) -> Result<()> {
    if args.get(key).is_some_and(|v| v.as_str() != Some(expected)) {
        return Err(denied());
    }
    Ok(())
}

fn authorize(scope: &McpInvocationScope, name: &str, args: &Value, env: &str) -> Result<()> {
    let thread = scope.thread.as_ref().ok_or_else(denied)?;
    if scope.authorize_tool_call(name).is_err()
        || scope.is_read_only_leaf()
        || scope.environment_id != env
        || !scope.capabilities.contains(&McpCapability::Orchestration)
        || thread.provider_instance_id.trim().is_empty()
        || thread.thread_id.trim().is_empty()
        || thread.provider_session_id.trim().is_empty()
    {
        return Err(denied());
    }
    bound(args, "environmentId", env)?;
    bound(args, "threadId", &thread.thread_id)
}

async fn execute(
    services: &Services,
    scope: &McpInvocationScope,
    name: &str,
    args: &Value,
) -> ResultValue {
    authorize(scope, name, args, &services.env)?;
    let t = scope.thread.as_ref().ok_or_else(denied)?;
    let shell = Arc::clone(services.shell.as_ref().ok_or_else(denied)?);
    let db = Arc::clone(shell.sqlite());
    let (caller, data) = db
        .read(|conn| Ok(lookup(conn, &t.thread_id, &t.provider_instance_id)?))
        .map_err(|_| denied())?;
    bound(args, "projectId", &caller.project)?;
    let write = !coop_mcp::find_builtin_tool(name)
        .ok_or_else(denied)?
        .readonly;
    if write && caller.interaction != "default" {
        return Err(denied());
    }
    let local = LOCAL_PRS.contains(&name)
        || matches!(name, "list_thread_issues" | "unlink_issue" | "link_issue");
    if write && !local && caller.mode != "full-access" {
        return Err(denied());
    }
    if name == "list_thread_pull_requests" || name == "list_thread_issues" {
        return links::list(&data, name, args);
    }
    let repo = origin(&caller.root).await?;
    bound(args, "host", HOST)?;
    if args
        .get("repository")
        .is_some_and(|v| !v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(&repo)))
    {
        return Err(denied());
    }
    let ctx = Context {
        shell,
        db,
        caller,
        repo,
    };
    if LOCAL_PRS.contains(&name) {
        return links::pulls(&ctx, name, args);
    }
    if name == "unlink_issue" {
        return links::issue(&ctx, ctx.number(args, true)?, None);
    }
    let api = api::Api::new(&ctx).await?;
    match name {
        "write_pull_request_guides" => guides::write(services, &api, args).await,
        "read_pull_request_guide" => {
            let mut response = pulls::execute(&api, name, args).await?;
            let n = response["number"].as_u64().ok_or_else(denied)?;
            response["run"] = guides::run(&services.guides, &ctx, n);
            Ok(response)
        }
        "list_issues" | "pull_request_list" => api.list(args, name == "list_issues").await,
        _ if ISSUES.contains(&name) => issues::execute(&api, name, args).await,
        _ => pulls::execute(&api, name, args).await,
    }
}

async fn origin(root: &str) -> Result<String> {
    let path = std::path::Path::new(root);
    if !path.is_absolute() || !path.join(".git").exists() {
        return Err(invalid("Project has no Git checkout."));
    }
    let mut cmd = coop_process_guard::silent_tokio_command("git");
    cmd.arg("-C")
        .arg(path)
        .args(["remote", "get-url", "origin"])
        .kill_on_drop(true);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_CONFIG_COUNT",
    ] {
        cmd.env_remove(key);
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(5), cmd.output())
        .await
        .map_err(|_| invalid("Git timed out."))?
        .map_err(|_| invalid("Git unavailable."))?;
    if !output.status.success() {
        return Err(invalid("Project origin unavailable."));
    }
    repository(
        std::str::from_utf8(&output.stdout)
            .map_err(|_| denied())?
            .trim(),
    )
}

fn repository(remote: &str) -> Result<String> {
    let r = GitHubForgeDriver
        .recognize_remote(remote)
        .filter(|r| r.host == HOST)
        .ok_or_else(|| invalid("A github.com project origin is required."))?;
    Ok(format!("{}/{}", r.owner, r.repo).to_ascii_lowercase())
}

fn positive(s: &str) -> Result<u64> {
    s.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && *n <= i32::MAX as u64 && n.to_string() == s)
        .ok_or_else(|| invalid("Invalid repository item number."))
}

fn from_url(repo: &str, url: &str, issue: bool) -> Result<u64> {
    let kind = if issue { "issues" } else { "pull" };
    let path = url
        .trim()
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let (base, num) = path.rsplit_once('/').ok_or_else(denied)?;
    if !base.eq_ignore_ascii_case(&format!("https://{HOST}/{repo}/{kind}")) {
        return Err(denied());
    }
    positive(num)
}

impl Context {
    fn number(&self, args: &Value, issue: bool) -> Result<u64> {
        let input = if issue {
            args["key"].as_str().map(positive).transpose()?
        } else {
            args["number"].as_u64()
        };
        if let Some(url) = args["url"].as_str() {
            let n = from_url(&self.repo, url, issue)?;
            if input.is_some_and(|v| v != n) {
                return Err(denied());
            }
            return Ok(n);
        }
        input
            .filter(|n| *n > 0 && *n <= i32::MAX as u64)
            .ok_or_else(|| invalid("Specify a repository item or URL."))
    }
    fn identity(&self, n: u64, issue: bool) -> Value {
        if issue {
            json!({"projectId":self.caller.project,"tracker":"github","host":HOST,"scope":self.repo,"key":n.to_string(),"url":format!("https://{HOST}/{}/issues/{n}",self.repo)})
        } else {
            json!({"host":HOST,"repository":self.repo,"number":n,"url":format!("https://{HOST}/{}/pull/{n}",self.repo)})
        }
    }
}
