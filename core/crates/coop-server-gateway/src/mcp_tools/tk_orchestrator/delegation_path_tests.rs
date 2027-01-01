use super::*;

#[tokio::test]
async fn paths_normalize_new_files_and_reject_overlaps_until_cancelled() -> TestResult {
    let (_home, services, scope) = fixture_in(".tmp/paths")?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let args = json!({"task":"write","title":"Writer","allowedPaths":[r".\src//new", "src/new/."],
        "interactionMode":"inherit","runtimeMode":"inherit","clientRequestId":"retry"});
    let first = execute(&services, &scope, "delegate_task", &args).await?;
    let replay = execute(&services, &scope, "delegate_task", &args).await?;
    assert_eq!(first["taskId"], replay["taskId"]);
    let projection = shell.thread_projection("parent")?;
    let tasks = projection["subagents"].as_array().ok_or("tasks")?;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["allowedPaths"], json!(["src/new"]));
    assert!(first.get("pathOverlapWarnings").is_none());

    for path in ["src", "src/new", "src/new/item.rs"] {
        let conflict = json!({"task":"also write","allowedPaths":[path]});
        let Err(McpError::InvalidRequest { reason }) =
            execute(&services, &scope, "delegate_task", &conflict).await
        else {
            return Err("overlap accepted or wrong error type".into());
        };
        for field in [
            required(&first, "taskId")?,
            "Writer",
            path,
            "src/new",
            "worktree",
        ] {
            assert!(reason.contains(field), "{reason}");
        }
    }
    let sibling = json!({"task":"sibling","allowedPaths":["src/newer"]});
    execute(&services, &scope, "delegate_task", &sibling).await?;
    let plan = json!({"task":"read","interactionMode":"plan","allowedPaths":["src/new"]});
    execute(&services, &scope, "delegate_task", &plan).await?;
    execute(
        &services,
        &scope,
        "task_cancel",
        &json!({"taskId":first["taskId"]}),
    )
    .await?;
    let replacement = json!({"task":"replacement","allowedPaths":["src/new"]});
    execute(&services, &scope, "delegate_task", &replacement).await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paths_competing_writers_across_parents_admit_exactly_one() -> TestResult {
    let (_home, services, scope) = fixture_in(".tmp/paths")?;
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let dispatch = |parent: &'static str, path: &'static str| -> TestResult<_> {
        let mut caller = scope.clone();
        caller.thread.as_mut().ok_or("scope")?.thread_id = parent.into();
        let barrier = Arc::clone(&barrier);
        let services = Arc::clone(&services);
        Ok(tokio::spawn(async move {
            let args = json!({"task":"write","title":parent,"allowedPaths":[path]});
            barrier.wait().await;
            execute(&services, &caller, "delegate_task", &args).await
        }))
    };
    let child_path = if cfg!(windows) { "SRC/new" } else { "src/new" };
    let (a, b) = tokio::try_join!(dispatch("parent", "src")?, dispatch("child", child_path)?)?;
    let (winner, reason) = match (a, b) {
        (Ok(winner), Err(McpError::InvalidRequest { reason }))
        | (Err(McpError::InvalidRequest { reason }), Ok(winner)) => (winner, reason),
        pair => return Err(format!("expected one writer, got {pair:?}").into()),
    };
    assert!(reason.contains(required(&winner, "taskId")?));
    let shell = services.shell.as_ref().ok_or("shell")?;
    let count = shell.sqlite().read(|db| {
        Ok(db.query_row(
            "SELECT count(*) FROM orchestration_v2_projection_subagents",
            [],
            |r| r.get::<_, i64>(0),
        )?)
    })?;
    assert_eq!(count, 1);
    Ok(())
}

#[tokio::test]
async fn paths_missing_declarations_warn_on_dispatch_and_replay() -> TestResult {
    let (_home, services, scope) = fixture_in(".tmp/paths")?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    spawn(shell, "child", "legacy")?;
    let args = json!({"task":"write","clientRequestId":"known","allowedPaths":["src"]});
    let result = execute(&services, &scope, "delegate_task", &args).await?;
    let warnings = &result["pathOverlapWarnings"];
    let warning = warnings[0].as_str().ok_or("warning")?;
    assert!(warning.contains("node:delegated-task:legacy"));
    assert!(warning.contains("allowedPaths"));
    let replay = execute(&services, &scope, "delegate_task", &args).await?;
    assert_eq!(replay["pathOverlapWarnings"], *warnings);
    Ok(())
}

#[tokio::test]
async fn paths_independent_workspaces_can_use_the_same_names() -> TestResult {
    let (home, services, scope) = fixture_in(".tmp/paths")?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let other_root = home.0.join("other");
    std::fs::create_dir(&other_root)?;
    shell.mutate_project(
        &json!({"type":"project.create","projectId":"second","title":"Other",
        "workspaceRoot":other_root,"commandId":"create-second"}),
    )?;
    shell.launch_thread(
        &json!({"commandId":"t2","threadId":"t2","projectId":"second","title":"Other",
        "initialMessage":{"messageId":"msg:t2","text":"hello","attachments":[]}}),
    )?;
    let args = json!({"task":"write","allowedPaths":["src"]});
    execute(&services, &scope, "delegate_task", &args).await?;
    let mut other = scope.clone();
    other.thread.as_mut().ok_or("scope")?.thread_id = "t2".into();
    let second = execute(&services, &other, "delegate_task", &args).await?;
    assert!(second.get("pathOverlapWarnings").is_none());
    Ok(())
}

#[tokio::test]
async fn paths_read_only_children_do_not_block_another_writer() -> TestResult {
    let (home, services, scope) = fixture_in(".tmp/paths")?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    crate::ws_rpc_settings::SettingsStore::open(&home.0).apply_patch(&json!({
        "agentPresets":[{"id":"inspector","name":"Inspector","readOnly":true}]
    }))?;
    let review = json!({"task":"inspect","allowedPaths":["src"],"presetId":"inspector"});
    let child = execute(&services, &scope, "delegate_task", &review).await?;
    let projection = shell.thread_projection(required(&child, "childThreadId")?)?;
    assert_eq!(projection["runs"][0]["presetReadOnly"], true);
    let args = json!({"task":"write","allowedPaths":["src"]});
    let writer = execute(&services, &scope, "delegate_task", &args).await?;
    assert_ne!(writer["taskId"], child["taskId"]);
    assert!(writer.get("pathOverlapWarnings").is_none());

    let reserved = shell.dispatch_command(
        &json!({"type":"thread.tag.set","commandId":"spoof-reserved",
        "threadId":writer["childThreadId"],"tag":"coop:read-only","tagged":true}),
    );
    assert!(matches!(
        reserved,
        Err(crate::GatewayError::BadRequest { .. })
    ));
    let other = json!({"task":"write","allowedPaths":["other"]});
    let second = execute(&services, &scope, "delegate_task", &other).await?;
    for (writer, args, change) in [
        (
            &writer,
            &args,
            json!({"type":"thread.tag.set","commandId":"tag-writer",
            "threadId":writer["childThreadId"],"tag":"read-only","tagged":true}),
        ),
        (
            &second,
            &other,
            json!({"type":"thread.interaction-mode.set","commandId":"plan-writer",
            "threadId":second["childThreadId"],"interactionMode":"plan"}),
        ),
    ] {
        shell.dispatch_command(&change)?;
        let before = shell.current_sequence();
        let Err(McpError::InvalidRequest { reason }) =
            execute(&services, &scope, "delegate_task", args).await
        else {
            return Err("Expected the existing writer to retain its path claim".into());
        };
        assert!(reason.contains(required(writer, "taskId")?), "{reason}");
        assert_eq!(shell.current_sequence(), before);
    }
    Ok(())
}

#[tokio::test]
async fn paths_worktree_allows_a_concurrent_shared_writer() -> TestResult {
    use crate::scheduled::worktree::git;
    let (home, services, scope) = fixture_in(".tmp/paths")?;
    let shell = services.shell.as_ref().ok_or("shell")?;
    let root = home.0.join("repo");
    std::fs::create_dir(&root)?;
    shell.mutate_project(&json!({"type":"project.update","projectId":"p",
        "commandId":"set-root","workspaceRoot":root}))?;
    git(&root, &["init", "-b", "main"]).await?;
    git(
        &root,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "-m",
            "base",
        ],
    )
    .await?;
    let args = json!({"task":"isolated","allowedPaths":["src"],"isolation":"worktree",
        "syncDirtyWorktree":false});
    let isolated = execute(&services, &scope, "delegate_task", &args).await?;
    assert_eq!(isolated["worktree"]["bound"], true);
    let shared = json!({"task":"shared","allowedPaths":["src/item.rs"]});
    let writer = execute(&services, &scope, "delegate_task", &shared).await?;
    assert!(writer.get("pathOverlapWarnings").is_none());
    let second = execute(&services, &scope, "delegate_task", &args).await?;
    assert_eq!(second["worktree"]["bound"], true);
    assert!(second.get("pathOverlapWarnings").is_none());
    Ok(())
}

#[cfg(any(windows, unix))]
#[tokio::test]
async fn paths_resolve_links_before_appending_missing_suffixes() -> TestResult {
    use coop_server_runtime::delegation_paths::resolve;
    use std::fs;
    let (home, _services, _scope) = fixture_in(".tmp/paths")?;
    let root = home.0.join("workspace");
    fs::create_dir_all(root.join("inside"))?;
    fs::create_dir(home.0.join("outside"))?;
    for (name, target) in [("alias", "workspace/inside"), ("escape", "outside")] {
        #[cfg(unix)]
        std::os::unix::fs::symlink(home.0.join(target), root.join(name))?;
        #[cfg(windows)]
        {
            let output = std::process::Command::new("cmd")
                .current_dir(&home.0)
                .args(["/D", "/C", "mklink", "/J"])
                .arg(format!(r"workspace\{name}"))
                .arg(target.replace('/', "\\"))
                .output()?;
            assert!(output.status.success(), "{output:?}");
        }
    }
    let real_root = root.canonicalize()?;
    assert_eq!(
        resolve(&real_root, "alias/new/item.rs")?,
        "inside/new/item.rs"
    );
    for path in [
        "escape",
        "escape/new/file",
        "new/../../outside",
        "alias/../outside",
    ] {
        assert!(resolve(&real_root, path).is_err(), "{path}");
    }
    fs::remove_dir(home.0.join("outside"))?;
    assert!(resolve(&real_root, "escape/new/file").is_err());
    Ok(())
}
