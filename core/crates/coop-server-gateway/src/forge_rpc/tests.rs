use super::*;

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn list_keeps_issue_state_and_limits_review_threads_to_the_target() -> TestResult {
    use axum::{
        Json, Router,
        routing::{get, post},
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let api = Api {
        client: GitHubSession::loopback(listener.local_addr()?)?,
        repo: "a/b".into(),
    };
    let app=Router::new()
    .route("/user",get(||async{Json(json!({"id":7,"login":"owner"}))}))
    .route("/repos/a/b/stacks",get(||async{Json(json!([{"number":10}]))}))
    .route("/repos/a/b/stacks/10",get(||async{Json(json!({"id":20,"number":10,"url":"stack","base":{"ref":"main"},"pull_requests":[
        {"number":1,"head":{"ref":"topic"},"state":"closed","merged_at":"2026-01-01T00:00:00Z"}]}))}))
    .route("/repos/a/b/pulls/1/files",get(||async{Json(json!([
        {"filename":"tests/fixtures/a.ts","additions":1,"deletions":2},
        {"filename":"tests/test.ts","additions":2,"deletions":3},
        {"filename":"CHANGELOG.md","additions":3,"deletions":4},
        {"filename":"Cargo.lock","additions":4,"deletions":5},
        {"filename":"src/model.ts","additions":5,"deletions":6}
    ]))}))
    .route("/repos/a/b/issues",get(||async{Json(json!([{"number":2,"pull_request":{}},{"number":1,"state":"closed",
        "state_reason":"not_planned","user":{"login":"owner"},"title":"Fix","html_url":"https://github.com/a/b/issues/1",
        "labels":[{"name":"triage","color":"abcdef"}],"assignees":[],"created_at":"2026-01-01T00:00:00Z",
        "updated_at":"2026-01-02T00:00:00Z","comments":3}]))}))
    .route("/graphql",post(|Json(req):Json<Value>|async move{
        assert_eq!(req["variables"]["after"],"cursor");
        Json(json!({"data":{"node":{"pullRequest":{"id":"target"},"comments":{"nodes":[{"id":"id","body":"message",
            "author":{"login":"owner"},"createdAt":"2026-01-02T00:00:00Z"}],"pageInfo":{"hasNextPage":true,"endCursor":"next"}}}}}))
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    api.verify_account(&json!({"expectedAccountId":"7"}))
        .await?;
    let stack = stats::stack(&api, 1).await?;
    assert_eq!(stack["layers"][0]["state"], "merged");
    assert_eq!(stack["base"], "main");
    assert!(
        stats::breakdown(&api, 1, &json!({"changed_files":6}))
            .await?
            .is_null()
    );
    let counts = stats::breakdown(&api, 1, &json!({"changed_files":5})).await?;
    for (index, kind) in ["mocks", "tests", "docs", "generated", "code"]
        .iter()
        .enumerate()
    {
        assert_eq!(counts[kind]["additions"], index + 1);
    }
    assert!(
        api.verify_account(&json!({"expectedAccountId":"8"}))
            .await
            .is_err()
    );
    let project = listing::Project {
        id: "p".into(),
        title: "P".into(),
        root: "/fixture".into(),
    };
    let (entries, more) = listing::page(
        &api,
        &project,
        &json!({"state":"closed","limit":2,"involvement":"authored","labels":["triage"]}),
        true,
        "owner",
        1,
    )
    .await?;
    assert!(more);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["state"]["name"], "Not planned");
    let req = json!({"threadId":"conversation","cursor":"cursor"});
    assert!(
        detail::thread(&api, &req, &json!({"node_id":"another"}))
            .await
            .is_err()
    );
    let comments = detail::thread(&api, &req, &json!({"node_id":"target"})).await?;
    assert_eq!(comments["comments"][0]["author"]["login"], "owner");
    assert_eq!(comments["nextCursor"], "next");
    server.abort();
    Ok(())
}

#[tokio::test]
async fn refresh_streams_follow_committed_links_and_per_environment_revision() -> TestResult {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("forge-{}", crate::random_hex(10)));
    std::fs::create_dir_all(&path)?;
    let db = Arc::new(SqliteKernel::open(&path.join("store.sqlite"))?);
    let shell = crate::ws_rpc_shell_store::ShellStore::new(db, path.clone());
    shell.dispatch_command(&json!({"type":"thread.create","commandId":"create","projectId":"p","threadId":"t","title":"Test"}))?;
    let WsRpcOutcome::LiveStream { mut rx, .. } = subscriptions::linked(&shell) else {
        return Err(invalid().into());
    };
    let link = json!({"type":"thread.pull-request.link","threadId":"t","commandId":"link","host":"github.com","repository":"a/b","number":7,
         "url":"https://github.com/a/b/pull/7","source":"manual"});
    let receipt = shell.dispatch_command(&link)?;
    assert_eq!(rx.recv().await, Some(receipt["sequence"].clone()));
    shell.dispatch_command(&link)?;
    shell.dispatch_command(&json!({"type":"thread.pull-request.unlink","threadId":"t","commandId":"unlink","host":"github.com","repository":"a/b","number":7}))?;
    assert_eq!(rx.recv().await, Some(json!(shell.current_sequence())));
    drop(rx);
    drop(shell);
    std::fs::remove_dir_all(path)?;
    let (revision, _) = tokio::sync::watch::channel(0);
    let WsRpcOutcome::LiveStream {
        mut rx,
        initial_chunks,
        ..
    } = subscriptions::refresh(&revision)
    else {
        return Err(invalid().into());
    };
    assert!(initial_chunks.is_empty());
    revision.send_modify(|r| *r += 1);
    assert_eq!(rx.recv().await, Some(json!(1)));
    let updates = Refreshes::default();
    updates.report("a/b#1".into(), json!(["open", true]));
    updates.report("a/b#1".into(), json!(["open", true]));
    updates.report("a/b#1".into(), json!(["open", false]));
    assert_eq!(*updates.revision.borrow(), 2);
    Ok(())
}

#[tokio::test]
async fn github_diff_read_and_review_writes_use_bound_paths() -> TestResult {
    use axum::{
        Json, Router,
        http::HeaderMap,
        routing::{get, post},
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let api = Api {
        client: GitHubSession::loopback(listener.local_addr()?)?,
        repo: "a/b".into(),
    };
    let app = Router::new()
        .route("/graphql",post(|Json(body):Json<Value>|async move{
            let query=body["query"].as_str().unwrap_or_default();
            if query.contains("IssueComment"){
                return Json(json!({"data":{"node":{"issue":{"id":"foreign"}}}}));
            }
            if query.contains("viewerViewedState"){
                return Json(json!({"data":{"node":{"files":{"nodes":[{"path":"test","viewerViewedState":"VIEWED"}],"pageInfo":{"hasNextPage":false}}}}}));
            }
            assert_eq!(body["variables"]["id"],"owned");
            assert_eq!(body["variables"]["content"],"THUMBS_UP");
            Json(json!({"data":{"addReaction":{"subject":{"id":"owned"}}}}))
        }))
        .route(
            "/repos/a/b/pulls/5",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers["accept"], "application/vnd.github.diff");
                "diff --git a/test b/test\n--- a/test\n+++ b/test\n@@ -1 +1 @@\n-a\n+b\n"
            }),
        )
        .route(
            "/repos/a/b/pulls/5/commits",
            get(|| async { Json(json!([{"sha":"b".repeat(40)}])) }),
        )
        .route(
            "/repos/a/b/commits/{sha}",
            get(|| async {
                Json(
                    json!({"sha":"b".repeat(40),"parents":[{"sha":"a".repeat(40)}],
               "files":[{"status":"renamed","previous_filename":"old.rs","filename":"new.rs"}]}),
                )
            }),
        )
        .route("/repos/a/b/contents/old.rs", get(|| async { "old" }))
        .route("/repos/a/b/contents/new.rs", get(|| async { "new" }))
        .route(
            "/repos/a/b/pulls/5/reviews",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["event"], "REQUEST_CHANGES");
                assert_eq!(body["comments"][0]["side"], "LEFT");
                assert_eq!(body["commit_id"], "b".repeat(40));
                Json(json!({"id":9}))
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let own = json!({"node_id":"owned"});
    let mut reaction = json!({"content":"thumbs-up","reacted":true,"subjectId":"foreign-comment"});
    assert!(activity::react(&api, &own, &reaction).await.is_err());
    reaction["subjectId"] = json!("owned");
    activity::react(&api, &own, &reaction).await?;
    assert_eq!(
        activity::viewed(&api, &own).await?["files"][0]["state"],
        "viewed"
    );
    let result = diff::read(&api, 5, &json!({"path":"test"})).await?;
    assert!(result["patch"].as_str().is_some_and(|v| v.contains("+b")));
    assert!(
        diff::read(&api, 5, &json!({"commit":"a".repeat(40)}))
            .await
            .is_err()
    );
    let mut file = json!({"commit":"b".repeat(40),"oldPath":"old.rs","newPath":"new.rs","changeType":"rename-changed"});
    assert_eq!(
        diff::contents(&api, 5, &file, &Value::Null).await?,
        json!({"oldContents":"old","newContents":"new"})
    );
    file["oldPath"] = json!("secret");
    assert!(diff::contents(&api, 5, &file, &Value::Null).await.is_err());
    let review = json!({"body":"review","verdict":"request-changes","comments":[{"path":"test","position":{"kind":"deleted","oldLine":7},"body":"why?"}]});
    writes::execute(
        &api,
        "pullRequests.submitReview",
        &review,
        5,
        &json!({"head":{"sha":"b".repeat(40)}}),
    )
    .await?;
    server.abort();
    Ok(())
}

#[test]
fn linked_threads_ignore_dismissed_stacks_and_deleted_threads() -> TestResult {
    let home = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("forge-{}", crate::random_hex(10)));
    std::fs::create_dir_all(&home)?;
    let db = SqliteKernel::open(&home.join("state.sqlite"))?;
    db.submit_write(|tx|{
        for (tid,source,deleted) in [("t","agent",None),("dismissed","stack-dismissed",None),("removed","agent",Some("now"))]{
            let data=json!({"pullRequests":[{"host":"github.com","repository":"a/b","number":5,"source":source}],"issues":[{"tracker":"github","host":"github.com","scope":"a/b","key":"77"}]});
            tx.execute("INSERT INTO orchestration_v2_projection_threads(thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,deleted_at,payload_json) VALUES(?1,'p','Thread','codex','full-access','default','now','now',?2,?3)",(tid,deleted,data.to_string()))?;
        }
        Ok(())
    })?;
    let data = reads::linked(
        &db,
        &json!({"projectId":"p","repository":"A/B","number":5}),
        false,
    )?;
    assert_eq!(rows(&data["threads"])?.len(), 1);
    assert_eq!(data["threads"][0]["id"], "t");
    let data = reads::linked(
        &db,
        &json!({"tracker":"github","host":"github.com","scope":"A/b","key":"77"}),
        true,
    )?;
    assert_eq!(rows(&data["threads"])?.len(), 2);
    drop(db);
    std::fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn patch_pages_keep_file_boundaries_and_reject_stale_cursors() -> Result<()> {
    let one = "diff --git a/first b/first\n--- a/first\n+++ b/first\n@@ -1 +1 @@\n-old\n+new\n";
    let two = "diff --git a/two words b/two words\n--- a/two words\n+++ b/two words\n@@ -0,0 +1 @@\n+two\n";
    let full = format!("{one}{two}");
    let first = diff::slice(&full, None, None, one.len())?;
    assert_eq!(first["patch"], one);
    let cursor = first["nextCursor"].as_str().ok_or_else(invalid)?;
    assert_eq!(
        diff::slice(&full, Some(cursor), None, one.len())?["patch"],
        two
    );
    assert!(diff::slice(&format!("{full}\n"), Some(cursor), None, one.len()).is_err());
    assert_eq!(
        diff::slice(&full, Some("ignored"), Some("two words"), 1)?["patch"],
        two
    );
    assert!(diff::slice(&full, None, Some("../first"), 1).is_err());
    Ok(())
}

#[test]
fn scopes_and_targets_reject_cross_project_writes() {
    let mut session = AuthenticatedSession {
        session_id: "a".into(),
        subject: "test".into(),
        scopes: vec!["orchestration:read".into()],
        method: "cookie".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    };
    assert!(authorize("pullRequests.summary", &session).is_ok());
    assert!(authorize("issues.setState", &session).is_err());
    session.scopes.push("source-control:write".into());
    assert!(authorize("issues.setState", &session).is_ok());
    session.is_mcp_client = true;
    assert!(authorize("pullRequests.update", &session).is_err());
    for repository in [
        "other/widget",
        "acme/../x",
        "acme/a?url=https://bad",
        "acme/widget/",
    ] {
        assert!(validate(&json!({"repository":repository}), "acme/widget", false).is_err());
    }
    assert!(
        validate(
            &json!({"repository":"Acme/Widget","host":"github.com"}),
            "acme/widget",
            false
        )
        .is_ok()
    );
    assert!(
        validate(
            &json!({"scope":"Acme/Widget","tracker":"gitlab"}),
            "acme/widget",
            true
        )
        .is_err()
    );
}

#[test]
fn stage3_remote_drivers_are_selected_from_origin() {
    for (remote, kind) in [
        ("git@github.com:org/repo.git", "github"),
        ("https://gitlab.com/org/team/repo.git", "gitlab"),
        ("git@bitbucket.org:org/repo.git", "bitbucket"),
        (
            "https://dev.azure.com/org/project/_git/repo",
            "azure-devops",
        ),
        ("https://git.cafe/org/repo.git", "gitcafe"),
        ("https://codeberg.org/org/repo.git", "forgejo"),
        ("https://origin.cursor.com/org/repo.git", "cursor-origin"),
    ] {
        assert_eq!(
            routes::recognize(remote).map(|r| r.forge_kind).as_deref(),
            Some(kind),
            "{remote}"
        );
    }
    assert!(routes::recognize("https://example.invalid/a/b").is_none());
}
