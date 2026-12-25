//! Stream concrete commit and push phases without changing unrelated staged entries.
use super::*;

static WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn commit(dir: &Path, p: &Value) -> RpcResult<Value> {
    let paths = match p.get("filePaths") {
        None => Vec::new(),
        Some(Value::Array(v)) if !v.is_empty() => {
            v.iter().map(review::path).collect::<RpcResult<Vec<_>>>()?
        }
        _ => return Err(bad("invalid selected files")),
    };
    let mut status = vec!["--literal-pathspecs", "status", "--porcelain", "-z", "--"];
    status.extend_from_slice(&paths);
    if git::run(dir, &status).await?.is_empty() {
        return Ok(json!({"status":"skipped_no_changes"}));
    }
    let msg = required(p, "commitMessage")?;
    if msg.encode_utf16().count() > 10_000 {
        return Err(bad("commit message too long"));
    }
    let mut add = vec!["--literal-pathspecs", "add", "-A", "--"];
    add.extend_from_slice(&paths);
    git::run(dir, &add).await?;
    let mut args = vec!["--literal-pathspecs", "commit", "-m", msg];
    if !paths.is_empty() {
        args.extend(["--only", "--"]);
        args.extend_from_slice(&paths);
    }
    git::run(dir, &args).await?;
    let id = review::revision(dir, "HEAD").await?;
    let subject = git::run(
        dir,
        &[
            "show",
            "-s",
            "--no-notes",
            "--no-show-signature",
            "--format=%s",
            &id,
        ],
    )
    .await?;
    Ok(json!({"status":"created","commitSha":id,"subject":subject.trim()}))
}

async fn push(dir: &Path) -> RpcResult<Value> {
    let branch = refs::branch(dir)
        .await?
        .ok_or_else(|| bad("detached HEAD"))?;
    let current = format!("refs/heads/{branch}");
    let upstream = git::run(
        dir,
        &[
            "for-each-ref",
            "--format=%(upstream:remotename)%00%(upstream:remoteref)",
            &current,
        ],
    )
    .await?;
    let (remote, target) = upstream
        .trim_end()
        .split_once('\0')
        .ok_or_else(unavailable)?;
    let setup = remote.is_empty();
    let (remote, target) = if setup {
        ("origin", current.as_str())
    } else {
        (remote, target)
    };
    if remote.starts_with('-') || remote == "." || !target.starts_with("refs/heads/") {
        return Err(bad("invalid upstream"));
    }
    let spec = format!("{current}:{target}");
    let mut args = vec!["push", "--porcelain"];
    if setup {
        args.push("--set-upstream");
    }
    args.extend(["--", remote, &spec]);
    let output = git::run(dir, &args).await?;
    let up_to_date = output.lines().any(|line| line.starts_with("=\t"));
    Ok(
        json!({"status":if up_to_date{"skipped_up_to_date"}else{"pushed"},
        "branch":branch,"upstreamBranch":format!("{remote}/{}",target.trim_start_matches("refs/heads/")),"setUpstream":setup}),
    )
}

pub(super) fn stream(dir: &Path, p: Value) -> RpcResult<WsRpcOutcome> {
    let phases = match required(&p, "action")? {
        "commit" => vec!["commit"],
        "push" => vec!["push"],
        "commit_push" => vec!["commit", "push"],
        _ => return Err(bad("unsupported stacked operation")),
    };
    if flag(&p, "featureBranch")? {
        return Err(bad("create the branch before committing"));
    }
    let base = json!({"cwd":p["cwd"],"action":p["action"],"actionId":required(&p,"actionId")?});
    let mut start = base.clone();
    start["kind"] = json!("action_started");
    start["phases"] = json!(phases);
    let (tx, rx) = mpsc::channel(4);
    let dir = dir.to_owned();
    tokio::spawn(async move {
        let _guard = WRITE.lock().await;
        let skipped = json!({"status":"skipped_not_requested"});
        let mut result = json!({"action":p["action"],"branch":skipped,"commit":skipped,"push":skipped,"pr":skipped});
        for phase in phases {
            let mut event = base.clone();
            event["kind"] = json!("phase_started");
            event["phase"] = json!(phase);
            event["label"] = json!(if phase == "commit" {
                "Committing changes"
            } else {
                "Pushing branch"
            });
            if tx.send(event).await.is_err() {
                return;
            }
            let output = if phase == "commit" {
                commit(&dir, &p).await
            } else {
                push(&dir).await
            };
            let _ = CHANGES.send(dir.clone());
            match output {
                Ok(v) => result[phase] = v,
                Err(e) => {
                    let mut failed = base.clone();
                    failed["kind"] = json!("action_failed");
                    failed["phase"] = json!(phase);
                    failed["message"] = json!(e.to_string());
                    let _ = tx.send(failed).await;
                    return;
                }
            }
        }
        let title = match result["push"]["status"].as_str() {
            Some("pushed") => "Branch pushed",
            Some("skipped_up_to_date") => "Branch already up to date",
            _ if result["commit"]["status"] == "created" => "Changes committed",
            _ => "No changes to commit",
        };
        result["toast"] = json!({"title":title,"cta":{"kind":"none"}});
        let mut end = base;
        end["kind"] = json!("action_finished");
        end["result"] = result;
        let _ = tx.send(end).await;
    });
    Ok(WsRpcOutcome::LiveStream {
        initial_chunks: vec![start],
        rx,
        is_terminal: false,
    })
}
