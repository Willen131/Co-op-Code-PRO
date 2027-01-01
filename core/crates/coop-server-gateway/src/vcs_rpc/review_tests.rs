use super::*;

#[tokio::test]
async fn selected_commit_push_and_pr_checkout_use_a_sandbox_remote() -> TestResult {
    let (fixture, db, repo, session) = setup()?;
    let remote = fixture.0.join("remote.git");
    fs::create_dir(&remote)?;
    run(&remote, &["init", "--bare", "-b", "main"])?;
    run(&repo, &["remote", "add", "origin", &git::display(&remote)])?;
    for (key, value) in [
        ("user.name", "test"),
        ("user.email", "test@example.org"),
        ("commit.gpgSign", "false"),
        ("core.hooksPath", ""),
    ] {
        run(&repo, &["config", "--local", key, value])?;
    }
    fs::write(repo.join("unrelated"), "private\n")?;
    run(&repo, &["add", "unrelated"])?;
    fs::write(repo.join("file.txt"), "selected\n")?;
    let action = json!({"actionId":"a","cwd":repo,"action":"commit_push","commitMessage":"selected change","filePaths":["file.txt"]});
    let WsRpcOutcome::LiveStream {
        initial_chunks,
        mut rx,
        ..
    } = dispatch("git.runStackedAction", action, &session, db.clone()).await?
    else {
        return Err("no action stream".into());
    };
    assert_eq!(initial_chunks[0]["kind"], "action_started");
    assert_eq!(rx.recv().await.ok_or("missing phase")?["phase"], "commit");
    assert_eq!(rx.recv().await.ok_or("missing phase")?["phase"], "push");
    let result = rx.recv().await.ok_or("missing action result")?;
    assert_eq!(result["kind"], "action_finished", "{result}");
    let sha = review::revision(&repo, "HEAD").await?;
    assert_eq!(result["result"]["commit"]["commitSha"], sha);
    assert_eq!(result["result"]["push"]["status"], "pushed");
    assert_eq!(
        git::run(&repo, &["diff", "--cached", "--name-only"])
            .await?
            .trim(),
        "unrelated"
    );
    run(&remote, &["update-ref", "refs/pull/7/head", &sha])?;
    let pr = json!({"number":7,"headBranch":"topic"});
    let worktree = hosted::materialize(&db, &repo, &fixture.0, "worktree", &pr, &sha).await?;
    assert_eq!(worktree["isOnPullRequestHead"], true);
    let checkout = Path::new(
        worktree["worktreePath"]
            .as_str()
            .ok_or("missing worktree")?,
    );
    assert_eq!(
        fs::read_to_string(checkout.join("file.txt"))?.trim(),
        "selected"
    );
    fs::write(checkout.join("file.txt"), "local edits")?;
    let reused = hosted::materialize(&db, &repo, &fixture.0, "worktree", &pr, &sha).await?;
    assert_eq!(reused["isOnPullRequestHead"], false);
    assert_eq!(
        fs::read_to_string(checkout.join("file.txt"))?,
        "local edits"
    );
    assert!(
        hosted::materialize(&db, &repo, &fixture.0, "local", &pr, &sha)
            .await
            .is_err()
    );
    for (method, p) in [
        (
            "sourceControl.lookupRepository",
            json!({"provider":"github","repository":"bad/../path"}),
        ),
        (
            "sourceControl.publishRepository",
            json!({"cwd":repo,"provider":"github","repository":"user/repo","visibility":"private"}),
        ),
        (
            "git.resolvePullRequest",
            json!({"cwd":repo,"reference":"https://github.com/other/repo/pull/7"}),
        ),
    ] {
        assert!(dispatch(method, p, &session, db.clone()).await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn review_lazily_expands_commit_and_workspace_without_staging_untracked_files() -> TestResult
{
    let (_dir, db, repo, session) = setup()?;
    let preview = |p| dispatch("review.getDiffPreview", p, &session, db.clone());
    let contents = |p| dispatch("review.getDiffFileContents", p, &session, db.clone());
    fs::write(repo.join("file.txt"), "edited\n")?;
    fs::write(repo.join("new name.txt"), "new\n")?;
    let original_index = fs::read(repo.join(".git/index"))?;
    let WsRpcOutcome::Unary(value) =
        preview(json!({"cwd":repo,"metadataOnly":true,"sourceKind":"working-tree"})).await?
    else {
        return Err("missing preview".into());
    };
    let src = &value["sources"][0];
    assert_eq!(src["patchesDeferred"], true);
    assert_eq!(src["diff"], "");
    assert_eq!(src["files"][0]["changeType"], "change");
    assert_eq!(src["files"][1]["changeType"], "new");
    let WsRpcOutcome::Unary(value)=preview(json!({"cwd":repo,"file":{"sourceKind":"working-tree","path":"new name.txt","previousPath":null}})).await? else{return Err("missing patch".into())};
    let diff = value["sources"][0]["diff"].as_str().ok_or("missing diff")?;
    assert!(diff.contains("+new"));
    assert!(!diff.contains("edited"));
    assert_eq!(fs::read(repo.join(".git/index"))?, original_index);
    let mut input = json!({"cwd":repo,"sourceKind":"working-tree","changeType":"change","baseRef":"HEAD","headRef":null,"oldPath":"file.txt","newPath":"file.txt"});
    let WsRpcOutcome::Unary(value) = contents(input.clone()).await? else {
        return Err("missing contents".into());
    };
    assert_eq!(value["oldContents"].as_str().ok_or("old")?.trim(), "old");
    assert_eq!(value["newContents"], "edited\n");
    for path in [
        "../test.sqlite",
        ".git/config",
        "./file.txt",
        "C:/windows/file",
        "../../outside",
    ] {
        input["newPath"] = json!(path);
        assert!(contents(input.clone()).await.is_err());
    }
    run(&repo, &["add", "file.txt"])?;
    run(&repo, &["commit", "-m", "edit"])?;
    let sha = git::run(&repo, &["rev-parse", "HEAD"]).await?;
    let WsRpcOutcome::Unary(value) = preview(json!({"cwd":repo,"commitSha":sha.trim()})).await?
    else {
        return Err("missing commit preview".into());
    };
    let src = &value["sources"][0];
    assert_eq!(src["commitSubject"], "edit");
    input["newPath"] = json!("file.txt");
    input["sourceKind"] = json!("commit");
    input["headRef"] = src["headRef"].clone();
    assert!(contents(input.clone()).await.is_err());
    input["baseRef"] = src["baseRef"].clone();
    let WsRpcOutcome::Unary(value) = contents(input).await? else {
        return Err("missing commit file".into());
    };
    assert_eq!(value["newContents"].as_str().ok_or("new")?.trim(), "edited");
    fs::create_dir(repo.join("userdata"))?;
    fs::write(repo.join("userdata/private.txt"), "private")?;
    let db = Arc::new(SqliteKernel::open(&repo.join("userdata/test.sqlite"))?);
    let snapshot = review::preview(
        Some(&repo),
        &json!({"cwd":repo,"sourceKind":"working-tree"}),
        &db,
    )
    .await?;
    assert_eq!(
        snapshot["sources"][0]["files"]
            .as_array()
            .ok_or("missing paths")?
            .len(),
        1
    );
    assert!(
        !snapshot["sources"][0]["diff"]
            .as_str()
            .ok_or("missing patch")?
            .contains("private")
    );
    assert!(
        review::contents(
            &repo,
            &json!({"sourceKind":"working-tree","changeType":"new",
        "oldPath":"userdata/private.txt","newPath":"userdata/private.txt"}),
            &db
        )
        .await
        .is_err()
    );
    Ok(())
}
