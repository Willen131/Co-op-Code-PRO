use super::*;
use crate::ws_rpc_shell_store::ShellStore;

#[tokio::test]
async fn clone_cancel_retry_publish_a_real_repository_and_guard_project() -> TestResult {
    let (fixture, db, repo, session) = setup()?;
    let home = fixture.0.join("home");
    let shell = Arc::new(ShellStore::new(db.clone(), home));
    let jobs = Jobs::default();
    let dest = fixture.0.join("cloned");
    let mut start = json!({"projectId":"copy","destinationPath":git::display(&dest),
        "title":"Copy","createdAt":"2026-12-22T00:00:00Z","remoteUrl":"https://secret@example.com/owner/repo"});
    let WsRpcOutcome::LiveStream {
        mut rx,
        initial_chunks,
        ..
    } = jobs
        .dispatch("subscribeProjectClones", &json!({}), &session, &db, &shell)
        .await?
    else {
        return Err("missing clone stream".into());
    };
    assert_eq!(initial_chunks, vec![json!([])]);
    assert!(
        jobs.dispatch("projectClone.start", &start, &session, &db, &shell)
            .await
            .is_err()
    );
    assert!(!dest.exists());
    start["remoteUrl"] = json!(git::display(&repo));
    let WsRpcOutcome::Unary(created) = jobs
        .dispatch("projectClone.start", &start, &session, &db, &shell)
        .await?
    else {
        return Err("no clone result".into());
    };
    assert_eq!(created["cwd"], git::display(&dest));
    assert!(jobs.check_project(&start).is_err());
    let WsRpcOutcome::Unary(cancelled) = jobs
        .dispatch("projectClone.cancel", &start, &session, &db, &shell)
        .await?
    else {
        return Err("no cancel result".into());
    };
    assert_eq!(cancelled["applied"], true);
    let mut last = 0;
    for (phase, retry) in [("cancelled", false), ("done", true)] {
        if retry {
            let WsRpcOutcome::Unary(applied) = jobs
                .dispatch("projectClone.retry", &start, &session, &db, &shell)
                .await?
            else {
                return Err("no retry result".into());
            };
            assert_eq!(applied["applied"], true);
        }
        loop {
            let next = rx.recv().await.ok_or("clone stream stopped")?;
            let seq = next[0]["sequence"].as_u64().ok_or("missing sequence")?;
            assert!(seq > last);
            last = seq;
            if next[0]["phase"] == "running" {
                continue;
            }
            assert_eq!(next[0]["phase"], phase);
            break;
        }
    }
    jobs.check_project(&start)?;
    assert_eq!(fs::read_to_string(dest.join("file.txt"))?.trim(), "old");
    run(&dest, &["rev-parse", "--verify", "HEAD"])?;
    let WsRpcOutcome::Unary(rejected) = jobs
        .dispatch("projectClone.retry", &start, &session, &db, &shell)
        .await?
    else {
        return Err("no retry result".into());
    };
    assert_eq!(rejected["applied"], false);
    Ok(())
}

#[tokio::test]
async fn worktree_progress_replays_and_cancel_holds_the_prepared_run() -> TestResult {
    let (fixture, db, _, mut session) = setup()?;
    let shell = Arc::new(ShellStore::new(db.clone(), fixture.0.join("home")));
    let jobs = Jobs::default();
    let payload = json!({"threadId":"a"});
    shell.dispatch_command(
        &json!({"type":"thread.create","threadId":"a","projectId":"p","commandId":"create"}),
    )?;
    let WsRpcOutcome::LiveStream {
        initial_chunks,
        mut rx,
        ..
    } = jobs
        .dispatch("subscribeWorktreeSetup", &payload, &session, &db, &shell)
        .await?
    else {
        return Err("no setup stream".into());
    };
    assert_eq!(initial_chunks, vec![Value::Null]);
    shell.dispatch_command(&json!({"type":"message.dispatch","threadId":"a","commandId":"prep","messageId":"m","text":"test","attachments":[],
        "dispatchMode":{"type":"defer_start","workspaceStrategy":{"type":"worktree","baseRef":"main","branch":"topic"}}}))?;
    let running = rx.recv().await.ok_or("no setup update")?;
    assert_eq!(running["phase"], "running");
    assert_eq!(running["baseRef"], "main");
    assert!(
        jobs.dispatch("worktreeSetup.cancel", &payload, &session, &db, &shell)
            .await
            .is_err()
    );
    session.scopes.push("orchestration:operate".into());
    let WsRpcOutcome::Unary(applied) = jobs
        .dispatch("worktreeSetup.cancel", &payload, &session, &db, &shell)
        .await?
    else {
        return Err("no cancel result".into());
    };
    assert_eq!(applied["cancelled"], true);
    let cancelled = rx.recv().await.ok_or("no terminal update")?;
    assert_eq!(cancelled["phase"], "cancelled");
    let WsRpcOutcome::LiveStream { initial_chunks, .. } = jobs
        .dispatch("subscribeWorktreeSetup", &payload, &session, &db, &shell)
        .await?
    else {
        return Err("no replay".into());
    };
    assert_eq!(initial_chunks, vec![cancelled]);
    let WsRpcOutcome::Unary(repeated) = jobs
        .dispatch("worktreeSetup.cancel", &payload, &session, &db, &shell)
        .await?
    else {
        return Err("no cancel result".into());
    };
    assert_eq!(repeated["cancelled"], false);
    Ok(())
}
