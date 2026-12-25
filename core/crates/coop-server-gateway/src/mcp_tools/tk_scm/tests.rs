use super::*;
use coop_mcp::{McpProfileTier, McpThreadScope};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

#[test]
fn scm_commands_commit_sync_replay_and_dismiss() -> TestResult {
    use crate::ws_rpc_shell_store::ShellStore;
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("scm-{}", crate::auth::random_hex(12)));
    std::fs::create_dir_all(&path)?;
    let open = || -> std::result::Result<_, coop_sqlite::SqliteError> {
        Ok(ShellStore::new(
            Arc::new(SqliteKernel::open(&path.join("test.sqlite"))?),
            path.clone(),
        ))
    };
    let store = open()?;
    store.dispatch_command(&json!({"type":"thread.create","commandId":"create","projectId":"p","threadId":"t","title":"Test"}))?;
    store.sqlite().submit_write(|tx| {
        tx.execute("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
        VALUES('p','example','/example','[]','now','now')",[])?;
        Ok(())
    })?;
    let key = json!({"threadId":"t","host":"GitHub.com","repository":"A/B","number":4});
    let command = |mut data: Value| {
        if let (Some(map), Some(fields)) = (data.as_object_mut(), key.as_object()) {
            map.extend(fields.clone());
        }
        data
    };
    let link = command(
        json!({"type":"thread.pull-request.link","commandId":"link","url":"https://github.com/a/b/pull/4","source":"stack"}),
    );
    let receipt = store.dispatch_command(&link)?;
    assert_eq!(receipt, store.dispatch_command(&link)?);
    let watch = command(
        json!({"type":"thread.pull-request.watch","commandId":"watch","watching":true,"until":"merged"}),
    );
    store.dispatch_command(&watch)?;
    let before = store.thread_projection("t")?["thread"].clone();
    assert_eq!(before["pullRequests"][0]["watch"]["until"], "merged");
    let sync = command(
        json!({"type":"thread.pull-request-link.sync","commandId":"sync",
        "snapshot":{"state":"open","title":"PR","headBranch":"test","baseBranch":"main","isDraft":false,
        "updatedAt":null,"syncedAt":"2026-12-22T01:00:00.000Z"},"stack":null}),
    );
    let mut malformed = sync.clone();
    malformed["snapshot"]["isDraft"] = json!("false");
    assert!(store.dispatch_command(&malformed).is_err());
    let mut rx = store.subscribe_thread("t");
    store.dispatch_command(&sync)?;
    let event = &rx.try_recv()?.event;
    assert_eq!(event.event_type, "thread.pull-request-link-updated");
    assert_eq!(event.payload["snapshot"]["title"], "PR");
    let issue = json!({"type":"thread.issue.link","commandId":"issue","threadId":"t","tracker":"github","host":"GitHub.com",
        "key":"44","projectId":"p","scope":"A/B","displayKey":"#44","title":"Bug","source":"manual","url":"https://github.com/a/b/issues/44"});
    store.dispatch_command(&issue)?;
    drop(store);
    let store = open()?;
    let reloaded = store.thread_projection("t")?["thread"].clone();
    assert_eq!(reloaded["issues"][0]["host"], "github.com");
    assert_eq!(reloaded["pullRequests"][0]["snapshot"]["title"], "PR");
    assert_eq!(
        reloaded["pullRequests"][0]["watch"],
        before["pullRequests"][0]["watch"]
    );
    store.dispatch_command(&json!({"type":"thread.issue.unlink","commandId":"remove","threadId":"t","tracker":"github","host":"github.com","scope":"a/b","key":"44"}))?;
    store.dispatch_command(&command(
        json!({"type":"thread.pull-request.unlink","commandId":"unlink"}),
    ))?;
    let after = store.thread_projection("t")?["thread"].clone();
    assert_eq!(after["issues"], json!([]));
    assert_eq!(after["pullRequests"][0]["source"], "stack-dismissed");
    assert!(after["pullRequests"][0].get("watch").is_none());
    let mut discovery = json!({"type":"thread.pull-request.sync","commandId":"discover","threadId":"t","projectId":"p","snapshotSequence":0,
       "expected":{"workspaceRoot":"/example","branch":null,"worktreePath":null,"linkedPullRequest":null,"branchPullRequest":null},
       "branchPullRequest":{"projectId":"p","repository":"a/b","number":9,"url":"https://github.com/a/b/pull/9"}});
    discovery["linkedPullRequest"] = discovery["branchPullRequest"].clone();
    assert!(store.dispatch_command(&discovery).is_err());
    discovery["snapshotSequence"] = json!(store.current_sequence());
    store.dispatch_command(&discovery)?;
    assert_eq!(
        store.thread_projection("t")?["thread"]["branchPullRequest"]["number"],
        9
    );
    drop(store);
    std::fs::remove_dir_all(path)?;
    Ok(())
}

#[test]
fn only_own_thread_with_matching_capabilities_can_call_scm() {
    let mut scope = McpInvocationScope {
        environment_id: "local".into(),
        request_namespace: "session".into(),
        thread: Some(McpThreadScope {
            thread_id: "thread".into(),
            provider_session_id: "session".into(),
            provider_instance_id: "provider".into(),
            subagent: false,
            profile_tier: McpProfileTier::FullEager,
            prewarmed_groups: vec![],
            read_only: false,
        }),
        client: None,
        capabilities: [McpCapability::Orchestration, McpCapability::Issues]
            .into_iter()
            .collect(),
        linked_environments: false,
        forge_available: true,
        issued_at_ms: 0,
    };
    assert!(
        authorize(
            &scope,
            "list_thread_issues",
            &json!({"threadId":"thread"}),
            "local"
        )
        .is_ok()
    );
    for args in [
        json!({"threadId":"other"}),
        json!({"environmentId":"other"}),
        json!({"threadId":null}),
    ] {
        assert!(authorize(&scope, "link_issue", &args, "local").is_err());
    }
    assert!(authorize(&scope, "ci_rerun", &json!({}), "local").is_err());
    scope.capabilities.insert(McpCapability::PullRequests);
    assert!(authorize(&scope, "ci_rerun", &json!({}), "local").is_ok());
    if let Some(t) = scope.thread.as_mut() {
        t.read_only = true;
    }
    assert!(authorize(&scope, "ci_rerun", &json!({}), "local").is_err());
}

#[test]
fn targets_cannot_change_repository_or_item_type() -> TestResult {
    assert!(pulls::local_branch("feature/add-tests"));
    assert!(!pulls::local_branch("foreign:feature/add-tests"));
    let repo = repository("git@github.com:Acme/Widget.git")?;
    assert_eq!(repo, "acme/widget");
    assert_eq!(
        from_url(
            &repo,
            "https://github.com/Acme/Widget/pull/22#review",
            false
        )?,
        22
    );
    for remote in [
        "https://github.com.evil/Acme/Widget",
        "https://github.com/../Widget",
        "git@github.com:foo/bar/extra",
    ] {
        assert!(repository(remote).is_err());
    }
    for url in [
        "https://github.com/other/widget/pull/22",
        "https://github.com/acme/widget/issues/22",
        "https://github.com@evil.example/acme/widget/pull/22",
        "https://github.com/acme/widget/pull/0",
        "https://github.com/acme/widget/pull/22/commits",
    ] {
        assert!(from_url(&repo, url, false).is_err());
    }
    let mut issue = json!({"number":22,"html_url":"https://github.com/acme/widget/issues/22"});
    issues::verify(&repo, 22, &issue)?;
    issue["pull_request"] = json!({});
    assert!(issues::verify(&repo, 22, &issue).is_err());
    Ok(())
}

#[test]
fn scoped_link_transaction_is_idempotent_and_rejects_stale_runs() -> TestResult {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("scm-{}", crate::auth::random_hex(12)));
    std::fs::create_dir_all(&path)?;
    let db = Arc::new(SqliteKernel::open(&path.join("test.sqlite"))?);
    let shell = Arc::new(crate::ws_rpc_shell_store::ShellStore::new(
        Arc::clone(&db),
        path.clone(),
    ));
    shell.dispatch_command(&json!({"type":"thread.create","commandId":"create","projectId":"p","threadId":"t","title":"Test"}))?;
    db.submit_write(|db|{
        db.execute_batch("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at)
        VALUES('p','example','/example','[]','now','now');
        INSERT INTO orchestration_v2_projection_runs(run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
        VALUES('run','t',1,'codex','running','now','{}');")?;
        Ok(())
    })?;
    assert!(db.read(|db| Ok(lookup(db, "t", "other")?)).is_err());
    let caller = db.read(|db| Ok(lookup(db, "t", "codex")?.0))?;
    let ctx = Context {
        db: Arc::clone(&db),
        shell,
        caller,
        repo: "a/b".into(),
    };
    for expected in [false, true] {
        assert_eq!(links::single(&ctx, 4, "agent")?["alreadyLinked"], expected);
    }
    let projected = db.read(|db| Ok(lookup(db, "t", "codex")?.1))?;
    let page = links::list(&projected, "list_thread_pull_requests", &json!({}))?;
    assert_eq!(page["pullRequests"][0]["number"], 4);
    let count:i64=db.read(|db|Ok(db.query_row("SELECT count(*) FROM orchestration_events e JOIN orchestration_command_receipts r ON e.command_id=r.command_id WHERE r.result_sequence=e.sequence AND json_extract(e.payload_json,'$.pullRequests[0].number')=4",[],|r|r.get(0))?))?;
    assert_eq!(count, 1);
    for (watching, was) in [(true, false), (true, true), (false, true), (false, false)] {
        let response = links::pulls(
            &ctx,
            if watching {
                "watch_pull_request"
            } else {
                "unwatch_pull_request"
            },
            &json!({"number":4}),
        )?;
        assert_eq!(response["watching"], watching);
        assert_eq!(response["wasWatching"], was);
    }
    let before = db.read(|db| Ok(lookup(db, "t", "codex")?.1))?;
    assert!(before["pullRequests"][0]["endedWatch"].is_object());
    db.submit_write(|db| {
        db.execute(
            "UPDATE orchestration_v2_projection_runs SET run_id='next'",
            [],
        )?;
        Ok(())
    })?;
    assert!(links::pulls(&ctx, "unlink_pull_request", &json!({"number":4})).is_err());
    assert_eq!(db.read(|db| Ok(lookup(db, "t", "codex")?.1))?, before);
    db.submit_write(|db| {
        db.execute("UPDATE projection_projects SET archived_at='now'", [])?;
        Ok(())
    })?;
    assert!(db.read(|db| Ok(lookup(db, "t", "codex")?)).is_err());
    drop(ctx);
    drop(db);
    std::fs::remove_dir_all(path)?;
    Ok(())
}

#[test]
fn ci_job_ownership_log_limits_and_diff_cursors() -> TestResult {
    let url = "https://github.com/a/b/actions/runs/55/job/432?pr=7";
    assert_eq!(ci::job_id("a/b", url), Some(432));
    assert_eq!(
        ci::job_id(
            "a/b",
            "https://github.com/a/b/runs/432?check_suite_focus=true"
        ),
        Some(432)
    );
    assert_eq!(ci::job_id("a/c", url), None);
    assert_eq!(
        ci::job_id("a/b", "https://example.com/a/b/actions/runs/55/job/432"),
        None
    );
    assert_eq!(
        ci::tail("one\ntwo\nthree\n", 2),
        ("two\nthree".to_owned(), true)
    );
    assert_eq!(ci::status(&json!({"conclusion":"timed_out"})), "failure");
    let diff = "界".repeat(40_000);
    let first = pulls::diff_page(&diff, 0)?;
    let next = first["nextCursor"]
        .as_str()
        .ok_or("missing cursor")?
        .parse()?;
    let second = pulls::diff_page(&diff, next)?;
    assert_eq!(
        first["patch"].as_str().ok_or("first")?.to_owned()
            + second["patch"].as_str().ok_or("second")?,
        diff
    );
    assert!(pulls::diff_page(&diff, 1).is_err());
    assert!(pulls::diff_page(&diff, usize::MAX).is_err());
    Ok(())
}

#[test]
fn multiline_review_keeps_commit_and_base_side() -> TestResult {
    let pr = json!({"node_id":"target"});
    pulls::verify_review_thread(&pr, &json!({"node":{"pullRequest":{"id":"target"}}}))?;
    assert!(
        pulls::verify_review_thread(&pr, &json!({"node":{"pullRequest":{"id":"other"}}})).is_err()
    );
    assert!(pulls::verify_review_thread(&json!({}), &json!({})).is_err());
    let mut args = json!({"verdict":"request-changes","comments":[{"path":"lib.rs","body":"fix","line":12,"startLine":7,"side":"old"}]});
    let payload = pulls::review(&args, "sha")?;
    assert_eq!(payload["event"], "REQUEST_CHANGES");
    assert_eq!(payload["commit_id"], "sha");
    assert_eq!(payload["comments"][0]["start_side"], "LEFT");
    args["comments"][0]["startLine"] = json!(15);
    assert!(pulls::review(&args, "sha").is_err());
    Ok(())
}
