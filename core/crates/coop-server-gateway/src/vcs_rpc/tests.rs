use super::*;
use std::{fs, process::Command};

#[path = "job_tests.rs"]
mod jobs_tests;
#[path = "review_tests.rs"]
mod review_tests;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Fixture(PathBuf);

async fn dispatch(
    method: &str,
    input: Value,
    session: &AuthenticatedSession,
    db: Arc<SqliteKernel>,
) -> RpcResult<WsRpcOutcome> {
    // setup() creates a state/test.sqlite under each isolated fixture home.
    let file = db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT file FROM pragma_database_list WHERE name='main'",
                [],
                |row| row.get::<_, String>(0),
            )?)
        })
        .map_err(|_| unavailable())?;
    let home = Path::new(&file)
        .ancestors()
        .nth(2)
        .ok_or_else(unavailable)?;
    let settings = crate::ws_rpc_settings::SettingsStore::open(home);
    super::dispatch(method, input, session, db, home, &settings).await
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(cwd: &Path, args: &[&str]) -> TestResult {
    let mut cmd = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(name);
        }
    }
    let out = cmd
        .arg("-C")
        .arg(cwd)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "core.hooksPath=",
        ])
        .args(args)
        .output()?;
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

fn setup() -> TestResult<(Fixture, Arc<SqliteKernel>, PathBuf, AuthenticatedSession)> {
    let path = std::env::temp_dir().join(format!("vcs-rpc-{}", crate::auth::random_hex(12)));
    fs::create_dir_all(&path)?;
    let fixture = Fixture(path.canonicalize()?);
    let repo = fixture.0.join("repo");
    fs::create_dir(&repo)?;
    run(&repo, &["init", "-b", "main"])?;
    run(&repo, &["config", "core.autocrlf", "false"])?;
    fs::write(repo.join("file.txt"), "old\n")?;
    run(&repo, &["add", "file.txt"])?;
    run(&repo, &["commit", "-m", "test"])?;
    fs::create_dir(fixture.0.join("state"))?;
    let db = Arc::new(SqliteKernel::open(&fixture.0.join("state/test.sqlite"))?);
    let root = repo.to_string_lossy().into_owned();
    db.submit_write(move|tx|{
        tx.execute("INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at) VALUES ('p','test',?1,'[]','now','now')",[root])?;
        Ok(())
    })?;
    let session = AuthenticatedSession {
        session_id: "s".into(),
        subject: "test".into(),
        scopes: vec!["orchestration:read".into(), "source-control:write".into()],
        method: "test".into(),
        jkt: None,
        is_mobile_access: false,
        is_mcp_client: false,
        expires_at: i64::MAX,
        renewable: false,
    };
    Ok((fixture, db, repo, session))
}

#[tokio::test]
async fn status_and_refs_follow_git() -> TestResult {
    let (_fixture, db, repo, session) = setup()?;
    run(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://private:secret@github.com/org/example.git",
        ],
    )?;
    run(&repo, &["branch", "feature"])?;
    run(
        &repo,
        &["update-ref", "refs/remotes/origin/feature", "HEAD"],
    )?;
    fs::write(repo.join("file.txt"), "first\nsecond\n")?;
    fs::write(repo.join("new file"), "new\n")?;
    let WsRpcOutcome::Unary(status) = dispatch(
        "vcs.refreshStatus",
        json!({"cwd":repo}),
        &session,
        db.clone(),
    )
    .await?
    else {
        return Err("expected status".into());
    };
    assert_eq!(status["isRepo"], true);
    assert_eq!(status["refName"], "main");
    assert_eq!(
        status["workingTree"]["files"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(status["workingTree"]["deletions"], 1);
    assert_eq!(status["sourceControlProvider"]["kind"], "github");
    assert!(!status.to_string().contains("secret"));
    let WsRpcOutcome::Unary(refs) = dispatch(
        "vcs.listRefs",
        json!({"cwd":repo,"limit":1}),
        &session,
        db.clone(),
    )
    .await?
    else {
        return Err("expected refs".into());
    };
    assert_eq!(refs["totalCount"], 2);
    assert_eq!(refs["nextCursor"], 1);
    assert_eq!(refs["refs"][0]["name"], "main");
    let WsRpcOutcome::Unary(remote) = dispatch(
        "vcs.listRefs",
        json!({"cwd":repo,"includeMatchingRemoteRefs":true,"refKind":"remote","query":"FEAT"}),
        &session,
        db,
    )
    .await?
    else {
        return Err("expected refs".into());
    };
    assert_eq!(remote["refs"][0]["name"], "origin/feature");
    Ok(())
}

#[tokio::test]
async fn denies_outside_paths_and_insufficient_scope() -> TestResult {
    let (fixture, db, repo, mut session) = setup()?;
    assert!(matches!(
        dispatch(
            "vcs.listRefs",
            json!({"cwd":fixture.0}),
            &session,
            db.clone()
        )
        .await,
        Err(GatewayError::Forbidden { .. })
    ));
    session.scopes.truncate(1);
    assert!(matches!(
        dispatch(
            "vcs.createRef",
            json!({"cwd":repo,"refName":"blocked"}),
            &session,
            db.clone()
        )
        .await,
        Err(GatewayError::Forbidden { .. })
    ));
    session.is_mobile_access = true;
    assert!(matches!(
        dispatch("subscribeVcsStatus", json!({"cwd":repo}), &session, db).await,
        Err(GatewayError::Forbidden { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn branch_subscription_observes_checkout_and_worktree_removal_is_checked() -> TestResult {
    let (fixture, db, repo, session) = setup()?;
    let WsRpcOutcome::LiveStream {
        initial_chunks,
        mut rx,
        ..
    } = dispatch(
        "subscribeVcsBranch",
        json!({"cwd":repo}),
        &session,
        db.clone(),
    )
    .await?
    else {
        return Err("expected stream".into());
    };
    assert_eq!(initial_chunks[0]["refName"], "main");
    dispatch(
        "vcs.createRef",
        json!({"cwd":repo,"refName":"topic","switchRef":true}),
        &session,
        db.clone(),
    )
    .await?;
    let changed = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await?
        .ok_or("stream ended")?;
    assert_eq!(changed["refName"], "topic");
    drop(rx);
    dispatch(
        "vcs.switchRef",
        json!({"cwd":repo,"refName":"main"}),
        &session,
        db.clone(),
    )
    .await?;
    let worktrees_root = fixture.0.join("worktrees");
    fs::create_dir_all(&worktrees_root)?;
    let target = worktrees_root.join("linked");
    run(&repo, &["worktree", "add", &git::display(&target), "topic"])?;
    let unrelated = fixture.0.join("unrelated");
    fs::create_dir(&unrelated)?;
    run(&unrelated, &["init", "-b", "other"])?;
    let records = [
        json!({"worktreePath":target}),
        json!({"worktreePath":unrelated}),
    ];
    db.submit_write(move |tx| {
        for (id,record) in records.into_iter().enumerate() {
            tx.execute(
                "INSERT INTO orchestration_v2_projection_threads
                 (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
                 VALUES (?1,'p','test','test','test','test','now','now',?2)",
                [id.to_string(),record.to_string()],
            )?;
        }
        Ok(())
    })?;
    let WsRpcOutcome::Unary(linked) =
        dispatch("vcs.listRefs", json!({"cwd":target}), &session, db.clone()).await?
    else {
        return Err("expected linked branch".into());
    };
    assert_eq!(linked["refs"][0]["name"], "topic");
    assert!(matches!(
        dispatch(
            "vcs.listRefs",
            json!({"cwd":unrelated}),
            &session,
            db.clone()
        )
        .await,
        Err(GatewayError::Forbidden { .. })
    ));
    for invalid in [&repo, &fixture.0, &unrelated] {
        assert!(
            dispatch(
                "vcs.removeWorktree",
                json!({"cwd":repo,"path":invalid,"force":true}),
                &session,
                db.clone()
            )
            .await
            .is_err()
        );
        assert!(repo.exists());
    }
    let common = repo.join(".git/worktrees/linked/commondir");
    let saved = fs::read(&common)?;
    fs::write(&common, git::display(&unrelated.join(".git")))?;
    let rejected = dispatch(
        "vcs.removeWorktree",
        json!({"cwd":repo,"path":target,"force":true}),
        &session,
        db.clone(),
    )
    .await;
    assert!(matches!(rejected, Err(GatewayError::Forbidden { .. })));
    assert!(target.join("file.txt").is_file());
    fs::write(&common, saved)?;
    run(&repo, &["worktree", "lock", &git::display(&target)])?;
    assert!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd":repo,"path":target,"force":true}),
            &session,
            db.clone()
        )
        .await
        .is_err()
    );
    assert!(target.join("file.txt").is_file());
    run(&repo, &["worktree", "unlock", &git::display(&target)])?;
    fs::write(target.join("file.txt"), "dirty\n")?;
    assert!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd":repo,"path":target}),
            &session,
            db.clone()
        )
        .await
        .is_err()
    );
    assert_eq!(fs::read_to_string(target.join("file.txt"))?, "dirty\n");
    assert!(matches!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd":repo,"path":target,"force":true}),
            &session,
            db.clone(),
        )
        .await,
        Err(GatewayError::BadRequest { .. })
    ));
    assert!(target.join("file.txt").is_file());
    db.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET deleted_at='now' WHERE thread_id='0'",
            [],
        )?;
        Ok(())
    })?;
    dispatch(
        "vcs.removeWorktree",
        json!({"cwd":repo,"path":target,"force":true}),
        &session,
        db,
    )
    .await?;
    assert!(!target.exists());
    Ok(())
}

#[tokio::test]
async fn discovery_and_init_publish_real_status() -> TestResult {
    let (fixture, db, _repo, session) = setup()?;
    let WsRpcOutcome::Unary(discovery) = dispatch(
        "server.discoverSourceControl",
        json!({}),
        &session,
        db.clone(),
    )
    .await?
    else {
        return Err("expected discovery".into());
    };
    assert_eq!(
        discovery["versionControlSystems"][0]["version"]["_tag"],
        "Some"
    );
    let new_dir = fixture.0.join("empty");
    fs::create_dir(&new_dir)?;
    let root = new_dir.to_string_lossy().into_owned();
    db.submit_write(move |tx| {
        tx.execute(
            "UPDATE projection_projects SET workspace_root=?1 WHERE project_id='p'",
            [root],
        )?;
        Ok(())
    })?;
    let input = json!({"cwd":new_dir});
    let WsRpcOutcome::LiveStream {
        initial_chunks,
        mut rx,
        ..
    } = dispatch("subscribeVcsStatus", input.clone(), &session, db.clone()).await?
    else {
        return Err("expected status stream".into());
    };
    assert_eq!(initial_chunks[0]["local"]["isRepo"], false);
    dispatch("vcs.init", input, &session, db).await?;
    let event = tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await?
        .ok_or("stream ended")?;
    assert_eq!(event["_tag"], "localUpdated");
    assert_eq!(event["local"]["isRepo"], true);
    Ok(())
}

#[tokio::test]
async fn review_and_pull_use_local_upstream() -> TestResult {
    let (_fixture, db, repo, session) = setup()?;
    run(&repo, &["switch", "-c", "ahead"])?;
    run(&repo, &["commit", "--allow-empty", "-m", "local change"])?;
    let WsRpcOutcome::Unary(review) = dispatch(
        "review.getBranchCommits",
        json!({"cwd":repo,"baseRef":"main"}),
        &session,
        db.clone(),
    )
    .await?
    else {
        return Err("expected review".into());
    };
    assert_eq!(review["commits"][0]["subject"], "local change");
    run(&repo, &["switch", "main"])?;
    run(&repo, &["branch", "--set-upstream-to=ahead"])?;
    for expected in ["pulled", "skipped_up_to_date"] {
        let WsRpcOutcome::Unary(result) =
            dispatch("vcs.pull", json!({"cwd":repo}), &session, db.clone()).await?
        else {
            return Err("expected pull".into());
        };
        assert_eq!(result["status"], expected);
    }
    Ok(())
}

#[tokio::test]
async fn repository_locks_share_linked_worktrees_but_allow_unrelated_writers() -> TestResult {
    let (fixture, _db, repo, _) = setup()?;
    let linked = fixture.0.join("linked");
    run(
        &repo,
        &["worktree", "add", "-b", "test", &git::display(&linked)],
    )?;
    let lock = locks::repository(&repo).await?;
    let other = locks::repository(&linked).await?;
    let guard = lock.read().await;
    assert!(other.try_read().is_ok());
    assert!(other.try_write().is_err());
    assert!(locks::repository(&fixture.0).await?.try_write().is_ok());
    drop(guard);
    let _writer = other.write().await;
    assert!(lock.try_read().is_err());
    Ok(())
}

#[tokio::test]
async fn checkout_guard_only_blocks_the_running_checkout() -> TestResult {
    let (_fixture, db, repo, session) = setup()?;
    db.submit_write(|tx| {
        tx.execute_batch("INSERT INTO orchestration_v2_projection_threads
            (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
            VALUES ('t','p','test','test','test','test','now','now','{}');
            INSERT INTO orchestration_v2_projection_runs(run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
            VALUES ('r','t',1,'test','running','now','{}');")?;
        Ok(())
    })?;
    dispatch(
        "vcs.createRef",
        json!({"cwd":repo,"refName":"topic"}),
        &session,
        db.clone(),
    )
    .await?;
    for (method, input) in [
        ("vcs.switchRef", json!({"cwd":repo,"refName":"topic"})),
        (
            "vcs.createRef",
            json!({"cwd":repo,"refName":"other","switchRef":true}),
        ),
        (
            "git.runStackedAction",
            json!({"cwd":repo,"action":"commit","actionId":"id","featureBranch":true}),
        ),
        ("vcs.pull", json!({"cwd":repo})),
    ] {
        assert!(matches!(dispatch(method,input,&session,db.clone()).await,
            Err(GatewayError::BadRequest{reason}) if reason.contains("run is active")));
    }
    assert_eq!(refs::branch(&repo).await?.as_deref(), Some("main"));
    let linked = repo.join("linked");
    run(
        &repo,
        &["worktree", "add", "-b", "linked", &git::display(&linked)],
    )?;
    let payload = json!({"worktreePath":linked}).to_string();
    db.submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json=?1 WHERE thread_id='t'",
            [payload],
        )?;
        Ok(())
    })?;
    locks::ensure_idle(&db, &repo).await?;
    assert!(locks::ensure_idle(&db, &linked).await.is_err());
    db.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET status='completed' WHERE run_id='r'",
            [],
        )?;
        Ok(())
    })?;
    locks::ensure_idle(&db, &linked).await?;
    Ok(())
}

#[tokio::test]
async fn stage3_branch_commit_and_stderr() -> TestResult {
    let (_fixture, db, repo, mut session) = setup()?;
    run(&repo, &["config", "user.name", "Test"])?;
    run(&repo, &["config", "user.email", "test@example.org"])?;
    fs::write(repo.join("file.txt"), "changed")?;
    fs::write(repo.join(".git/index.lock"), "locked")?;
    let failure = git::run(&repo, &["add", "file.txt"]).await;
    assert!(
        matches!(failure,Err(GatewayError::ServiceUnavailable{reason}) if reason.contains("index.lock"))
    );
    fs::remove_file(repo.join(".git/index.lock"))?;
    let WsRpcOutcome::LiveStream { mut rx, .. } = dispatch(
        "git.runStackedAction",
        json!({
            "actionId":"test","action":"commit","featureBranch":true,"cwd":repo
        }),
        &session,
        db.clone(),
    )
    .await?
    else {
        return Err("missing stream".into());
    };
    let mut end = Value::Null;
    while let Some(event) = rx.recv().await {
        end = event;
    }
    assert_eq!(end["kind"], "action_finished", "{end}");
    assert_eq!(end["result"]["branch"]["status"], "created");
    assert_eq!(end["result"]["commit"]["subject"], "chore: update file.txt");
    session.is_mobile_access = true;
    session.scopes.truncate(1);
    dispatch("vcs.status", json!({"cwd":repo}), &session, db.clone()).await?;
    assert!(matches!(
        dispatch(
            "vcs.listRefs",
            json!({"cwd":repo,"refresh":true}),
            &session,
            db
        )
        .await,
        Err(GatewayError::Forbidden { .. })
    ));
    Ok(())
}

#[tokio::test]
async fn remove_worktree_enforces_managed_roots_project_roots_and_non_force() -> TestResult {
    let (fixture, db, repo, session) = setup()?;
    let custom_root = fixture.0.join("custom-wt");
    let legacy_root = fixture.0.join("legacy-wt");
    fs::create_dir_all(fixture.0.join("userdata"))?;
    let bad_root = if cfg!(windows) { r"C:\" } else { "/" };
    fs::write(
        fixture.0.join("userdata/settings.json"),
        json!({
            "worktreesDirectory": git::display(&custom_root),
            "previousWorktreesDirectories": [git::display(&legacy_root), bad_root, format!("{}/..", git::display(&custom_root))],
        })
        .to_string(),
    )?;

    let managed = [
        (fixture.0.join("worktrees/wt-default"), "wt-default"),
        (custom_root.join("repo/wt-custom"), "wt-custom"),
        (legacy_root.join("repo/wt-legacy"), "wt-legacy"),
    ];
    for (wt, branch) in &managed {
        if let Some(parent) = wt.parent() {
            fs::create_dir_all(parent)?;
        }
        run(&repo, &["worktree", "add", "-b", branch, &git::display(wt)])?;
        fs::write(wt.join("file.txt"), "dirty\n")?;
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd": repo, "path": wt, "force": true}),
            &session,
            db.clone(),
        )
        .await?;
        assert!(!wt.exists(), "managed worktree should be removed: {wt:?}");
    }

    let deep = fixture.0.join("worktrees/a/b/wt-deep");
    if let Some(parent) = deep.parent() {
        fs::create_dir_all(parent)?;
    }
    run(
        &repo,
        &["worktree", "add", "-b", "wt-deep", &git::display(&deep)],
    )?;
    assert!(matches!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd": repo, "path": deep, "force": true}),
            &session,
            db.clone(),
        )
        .await,
        Err(GatewayError::Forbidden { .. })
    ));
    assert!(deep.is_dir());

    let external = fixture.0.join("external-wt");
    run(
        &repo,
        &["worktree", "add", "-b", "wt-ext", &git::display(&external)],
    )?;
    assert!(matches!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd": repo, "path": external, "force": true}),
            &session,
            db.clone(),
        )
        .await,
        Err(GatewayError::Forbidden { .. })
    ));
    assert!(external.is_dir());
    dispatch(
        "vcs.removeWorktree",
        json!({"cwd": repo, "path": external, "force": false}),
        &session,
        db.clone(),
    )
    .await?;
    assert!(!external.exists());

    for force in [false, true] {
        assert!(matches!(
            dispatch(
                "vcs.removeWorktree",
                json!({"cwd": repo, "path": repo, "force": force}),
                &session,
                db.clone(),
            )
            .await,
            Err(GatewayError::Forbidden { .. })
        ));
        assert!(repo.join(".git").is_dir());
    }

    let proj_wt = fixture.0.join("worktrees/project-in-wt");
    run(
        &repo,
        &["worktree", "add", "-b", "wt-proj", &git::display(&proj_wt)],
    )?;
    let proj_wt_str = git::display(&proj_wt);
    db.submit_write(move |tx| {
        tx.execute(
            "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at) VALUES ('p2','nested',?1,'[]','now','now')",
            [proj_wt_str],
        )?;
        Ok(())
    })?;
    assert!(matches!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd": repo, "path": proj_wt, "force": true}),
            &session,
            db.clone(),
        )
        .await,
        Err(GatewayError::Forbidden { .. })
    ));
    assert!(matches!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd": proj_wt, "path": repo, "force": true}),
            &session,
            db,
        )
        .await,
        Err(GatewayError::Forbidden { .. })
    ));
    assert!(proj_wt.is_dir() && repo.join(".git").is_dir());
    Ok(())
}

#[tokio::test]
async fn remove_worktree_force_checks_active_threads_slash_aliases_and_links() -> TestResult {
    let (fixture, db, repo, session) = setup()?;
    let worktrees_root = fixture.0.join("worktrees");
    let shared_wt = worktrees_root.join("repo/shared-wt");
    if let Some(parent) = shared_wt.parent() {
        fs::create_dir_all(parent)?;
    }
    run(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "wt-shared",
            &git::display(&shared_wt),
        ],
    )?;

    let slash_alias = format!("{}/", git::display(&shared_wt).replace('\\', "/"));
    let stored_alias = json!({"worktreePath": slash_alias}).to_string();
    db.submit_write(move |tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads
             (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
             VALUES ('active-1','p','shared','test','test','test','now','now',?1)",
            [stored_alias],
        )?;
        Ok(())
    })?;
    assert!(matches!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd": repo, "path": shared_wt, "force": true}),
            &session,
            db.clone(),
        )
        .await,
        Err(GatewayError::BadRequest { reason }) if reason.contains("active thread")
    ));
    assert!(shared_wt.is_dir());

    let stored_native = json!({"worktreePath": git::display(&shared_wt)}).to_string();
    db.submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json=?1 WHERE thread_id='active-1'",
            [stored_native],
        )?;
        Ok(())
    })?;
    assert!(matches!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd": repo, "path": slash_alias, "force": true}),
            &session,
            db.clone(),
        )
        .await,
        Err(GatewayError::BadRequest { .. })
    ));
    assert!(shared_wt.is_dir());

    db.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET deleted_at='now' WHERE thread_id='active-1'",
            [],
        )?;
        Ok(())
    })?;
    dispatch(
        "vcs.removeWorktree",
        json!({"cwd": repo, "path": slash_alias, "force": true}),
        &session,
        db.clone(),
    )
    .await?;
    assert!(!shared_wt.exists());

    let dot_wt = worktrees_root.join("dot-wt");
    run(
        &repo,
        &["worktree", "add", "-b", "wt-dot", &git::display(&dot_wt)],
    )?;
    let dot_path = format!("{}/./dot-wt", git::display(&worktrees_root));
    assert!(matches!(
        dispatch(
            "vcs.removeWorktree",
            json!({"cwd": repo, "path": dot_path, "force": true}),
            &session,
            db.clone(),
        )
        .await,
        Err(GatewayError::Forbidden { .. })
    ));
    assert!(dot_wt.is_dir());

    let ext_target = fixture.0.join("ext-link-target");
    run(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "wt-link",
            &git::display(&ext_target),
        ],
    )?;
    let link_wt = worktrees_root.join("link-wt");
    #[cfg(unix)]
    let link_created = std::os::unix::fs::symlink(&ext_target, &link_wt).is_ok();
    #[cfg(windows)]
    let link_created = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &git::display(&link_wt),
            &git::display(&ext_target),
        ])
        .output()
        .is_ok_and(|out| out.status.success());
    if link_created {
        for candidate in [
            git::display(&link_wt),
            format!("{}/", git::display(&link_wt)),
        ] {
            assert!(matches!(
                dispatch(
                    "vcs.removeWorktree",
                    json!({"cwd": repo, "path": candidate, "force": true}),
                    &session,
                    db.clone(),
                )
                .await,
                Err(GatewayError::Forbidden { .. })
            ));
        }
        assert!(ext_target.join("file.txt").is_file());
        #[cfg(unix)]
        let _ = fs::remove_file(&link_wt);
        #[cfg(windows)]
        let _ = fs::remove_dir(&link_wt);
    }
    Ok(())
}
