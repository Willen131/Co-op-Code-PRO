//! Real HTTP calls, isolated project, local catalog and SQLite event sink.
use super::*;

async fn start(env: &TestEnv, client: &Client, isolation: &str) -> TestResult<Value> {
    let body = call_tool(
        client,
        env,
        1,
        "coop_direct_session",
        json!({
            "action":"start","title":"Parent","prompt":"Coordinate","projectId":"p",
            "isolation":isolation
        }),
    )
    .await?;
    Ok(structured_content(&body, "start")?.clone())
}

#[tokio::test]
async fn direct_child_persists_lineage_driver_and_user_review() -> TestResult {
    let home = TempDir::new("delegated-shared")?;
    let env = configured(&home).await?;
    let client = http_client()?;
    let parent = start(&env, &client, "root").await?;
    let id = parent["threadId"].as_str().ok_or("parent")?;
    let body = call_tool(&client,&env,2,DISPATCH,json!({
        "parentThreadId":id,"title":"Review","prompt":"Check one change","presetId":"inspect-only"
    })).await?;
    let child = structured_content(&body, "delegate")?;
    assert_review(&env, child, "gemini-4-neon")?;
    assert_eq!(child["isolation"], "shared");
    assert_eq!(child["parentThreadId"], id);
    assert_eq!(child["parentRunId"], parent["runId"]);
    let sequence = env.shell.sqlite().read(|db| Ok(db.query_row(
        "SELECT result_sequence FROM orchestration_command_receipts WHERE aggregate_id=?1 AND command_type='delegated_task.request' AND status='accepted'",
        [id],|r| r.get::<_,i64>(0))?))?;
    assert_eq!(child["sequence"], sequence);
    let projection = env
        .shell
        .thread_projection(child["threadId"].as_str().ok_or("child")?)?;
    assert_eq!(projection["thread"]["title"], "Review");
    assert_eq!(projection["thread"]["lineage"], child["lineage"]);
    assert_eq!(
        projection["thread"]["lineage"]["relationshipToParent"],
        "subagent"
    );
    assert_eq!(projection["runs"][0]["id"], child["runId"]);
    assert_eq!(projection["runs"][0]["delegatedTaskId"], child["taskId"]);
    let parent = env.shell.thread_projection(id)?;
    let task = &parent["subagents"][0];
    assert_eq!(task["childThreadId"], child["threadId"]);
    assert_eq!(task["id"], child["taskId"]);
    assert_eq!(task["parentNodeId"], child["parentNodeId"]);
    assert_eq!(task["driver"], "antigravity");
    assert_eq!(task["providerInstanceId"], "work");
    assert_eq!(task["approvalDelegation"], "user");
    assert_eq!(task["completionWake"], "never");
    let stopped = call_tool(&client, &env, 3, "coop_stop_thread", json!({"threadId":id})).await?;
    structured_content(&stopped, "stop")?;
    assert_eq!(
        env.shell.thread_projection(id)?["runs"][0]["status"],
        "interrupted"
    );
    let retry = call_tool(
        &client,
        &env,
        4,
        DISPATCH,
        json!({
            "parentThreadId":id,"title":"Late","prompt":"Late","presetId":"builder"
        }),
    )
    .await?;
    assert!(retry.get("error").is_some() || retry["result"]["isError"] == true);
    env.shutdown().await
}

#[tokio::test]
async fn invalid_parent_and_workspace_options_never_launch_or_register() -> TestResult {
    let home = TempDir::new("delegated-denied")?;
    let env = configured(&home).await?;
    let client = http_client()?;
    let parent = start(&env, &client, "root").await?;
    let id = &parent["threadId"];
    let path = home.0.join("project/new");
    std::fs::create_dir(&path)?;
    let before = env.shell.current_sequence();
    let mut rejected = vec![
        json!({"parentThreadId":id,"tasks":[review()],"prompt":"extra"}),
        json!({"parentThreadId":null,"tasks":[review()]}),
        json!({"parentThreadId":id,"tasks":[]}),
        json!({"parentThreadId":id,"tasks":vec![review();9]}),
        json!({"parentThreadId":id,"workspacePath":path,"title":"Task","prompt":"Go","presetId":"builder"}),
    ];
    for value in [
        Value::Null,
        json!(""),
        json!("  "),
        json!(123),
        json!("absent"),
        json!(format!(" {id}")),
    ] {
        let mut args = review();
        args["parentThreadId"] = value;
        rejected.push(args);
    }
    for (key, value) in [
        ("runtimeMode", json!("auto")),
        ("isolation", json!("root")),
        ("projectId", json!("other")),
        ("approvalDelegation", json!("parent")),
        ("completionWake", json!("always")),
        ("syncDirtyWorktree", json!(false)),
    ] {
        let mut args =
            json!({"parentThreadId":id,"title":"Task","prompt":"Go","presetId":"builder"});
        args[key] = value;
        rejected.push(args);
    }
    let mut read_only = review();
    read_only["parentThreadId"] = id.clone();
    read_only["isolation"] = json!("worktree");
    rejected.push(read_only);
    for (i, args) in rejected.into_iter().enumerate() {
        let body = call_tool(&client, &env, i as u64 + 2, DISPATCH, args.clone()).await?;
        assert!(
            body.get("error").is_some() || body["result"]["isError"] == true,
            "{args} -> {body}"
        );
        assert_eq!(env.shell.current_sequence(), before);
    }
    assert!(!home.0.join("worktrees").exists());
    env.shutdown().await
}

fn git(root: &Path, args: &[&str]) -> TestResult {
    let status = std::process::Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=",
        ])
        .args(args)
        .status()?;
    assert!(status.success(), "git {args:?}");
    Ok(())
}

#[tokio::test]
async fn batch_inherits_direct_checkout_and_syncs_only_selected_worktrees() -> TestResult {
    let home = TempDir::new("delegated-batch")?;
    let env = configured(&home).await?;
    let root = home.0.join("project");
    git(&root, &["init", "--quiet"])?;
    git(&root, &["commit", "--allow-empty", "--quiet", "-m", "base"])?;
    let client = http_client()?;
    let parent = start(&env, &client, "worktree").await?;
    let path = Path::new(parent["worktreePath"].as_str().ok_or("parent path")?);
    std::fs::write(path.join("local.txt"), "parent only")?;
    let body=call_tool(&client,&env,2,DISPATCH,json!({
        "parentThreadId":parent["threadId"],"tasks":[
            {"title":"Shared","prompt":"Check","presetId":"builder","isolation":"shared"},
            {"title":"Copy","prompt":"Check","presetId":"builder","isolation":"worktree"},
            {"title":"Clean","prompt":"Check","presetId":"builder","isolation":"worktree","syncDirtyWorktree":false},
            {"title":"Denied","prompt":"Check","presetId":"builder","parentThreadId":null}
        ]
    })).await?;
    let batch = structured_content(&body, "batch")?;
    assert_eq!(batch["succeeded"], 3, "{batch}");
    assert_eq!(batch["failed"], 1);
    let rows = &batch["results"];
    assert_eq!(rows[3]["ok"], false);
    assert_eq!(rows[0]["worktreePath"], parent["worktreePath"]);
    assert_ne!(rows[1]["worktreePath"], rows[2]["worktreePath"]);
    for i in 0..3 {
        let child = &rows[i];
        assert_eq!(child["index"], i);
        assert_eq!(child["parentRunId"], parent["runId"]);
        let projection = env
            .shell
            .thread_projection(child["threadId"].as_str().ok_or("child")?)?;
        assert_eq!(projection["thread"]["worktreePath"], child["worktreePath"]);
        // This integration server has no provider executor. Its synchronous
        // start failure must also be visible in the response.
        assert_eq!(projection["runs"][0]["status"], "failed");
        assert_eq!(child["status"], "failed");
        let dest = Path::new(child["worktreePath"].as_str().ok_or("child path")?);
        assert_eq!(dest.join("local.txt").exists(), i != 2);
        if i != 0 {
            assert_ne!(dest, path);
            let sequence=env.shell.sqlite().read(|db|Ok(db.query_row(
                "SELECT result_sequence FROM orchestration_command_receipts WHERE aggregate_id=?1 AND command_type='prepared-run.release' AND status='accepted'",
                [child["threadId"].as_str()],|r|r.get::<_,i64>(0))?))?;
            assert_eq!(child["sequence"], sequence);
        }
    }
    env.shutdown().await
}
