use super::*;
use std::{fs, process::Command};

#[path = "job_tests.rs"]
mod jobs_tests;
#[path = "review_tests.rs"]
mod review_tests;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Fixture(PathBuf);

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
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../.tmp")
        .join(format!("vcs-rpc-{}", crate::auth::random_hex(12)));
    fs::create_dir_all(&path)?;
    let fixture = Fixture(path.canonicalize()?);
    let repo = fixture.0.join("repo");
    fs::create_dir(&repo)?;
    run(&repo, &["init", "-b", "main"])?;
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
    let target = fixture.0.join("linked");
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
