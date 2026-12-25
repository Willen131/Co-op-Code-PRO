use super::*;
use coop_vcs::checkpoint_ref_for_scope;
use std::{
    fs,
    path::{Path, PathBuf},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
const TURN: &str = "orchestration.getTurnDiff";
const FULL: &str = "orchestration.getFullThreadDiff";

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> TestResult<String> {
    let mut cmd = coop_process_guard::silent_command("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    let out = cmd
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "core.hooksPath=",
        ])
        .args(args)
        .output()?;
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_string())
}

fn setup() -> TestResult<(Fixture, SqliteKernel, PathBuf)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/tmp")
        .join(format!("checkpoint-diff-{}", crate::auth::random_hex(12)));
    fs::create_dir_all(&dir)?;
    let fixture = Fixture(dir.canonicalize()?);
    let repo = fixture.0.join("repo");
    fs::create_dir(&repo)?;
    let db = SqliteKernel::open(&fixture.0.join("test.sqlite"))?;
    let cwd = repo.to_string_lossy().into_owned();
    db.submit_write(move |tx| {
        tx.execute(
            "INSERT INTO projection_projects
                 (project_id,title,workspace_root,scripts_json,created_at,updated_at)
                 VALUES ('p','test',?1,'[]','now','now')",
            [&cwd],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads
                 (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,
                  created_at,updated_at,payload_json)
                 VALUES ('t','p','test','codex','full-access','default','now','now','{}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_checkpoint_scopes
                 (scope_id,thread_id,node_id,kind,ordinal_within_parent,advances_app_run_count,
                  created_at,payload_json)
                 VALUES ('scope','t','node','root_run',0,1,'now',json_object('cwd',?1))",
            [&cwd],
        )?;
        for (n, status, count) in [
            (1, "completed", Some(1)),
            (2, "stopped", None),
            (3, "completed", Some(2)),
        ] {
            tx.execute(
                "INSERT INTO orchestration_v2_projection_runs
                 (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
                 VALUES (?1,'t',?1,'codex',?2,'now','{}')",
                rusqlite::params![n, status],
            )?;
            tx.execute(
                "INSERT INTO orchestration_v2_projection_checkpoints
                 (checkpoint_id,thread_id,scope_id,run_id,node_id,ordinal_within_scope,
                  app_run_ordinal,status,captured_at,payload_json)
                 VALUES (?1,'t','scope',?1,'node',?1,?2,'ready','now',json_object('ref',?3))",
                rusqlite::params![n, count, checkpoint_ref_for_scope("scope", n)],
            )?;
        }
        Ok(())
    })?;
    Ok((fixture, db, repo))
}

#[test]
fn validates_range_before_empty_shortcut() -> TestResult {
    let (_fixture, db, _) = setup()?;
    for bad in [
        json!({"threadId":"t","fromTurnCount":2,"toTurnCount":1}),
        json!({"threadId":"t","fromTurnCount":0,"toTurnCount":0,"ignoreWhitespace":null}),
        json!({"threadId":"t","fromTurnCount":-1,"toTurnCount":0}),
        json!({"threadId":"t","toTurnCount":0}),
    ] {
        assert!(matches!(
            dispatch(TURN, &bad, &db),
            Err(GatewayError::BadRequest { .. })
        ));
    }
    let empty = json!({"threadId":"t","fromTurnCount":0,"toTurnCount":0,"diff":""});
    assert_eq!(
        dispatch(FULL, &json!({"threadId":"t","toTurnCount":0}), &db)?,
        empty
    );
    assert_eq!(dispatch(TURN, &empty, &db)?, empty);
    Ok(())
}

fn history(repo: &Path) -> TestResult {
    git(repo, &["init", "-b", "main"])?;
    git(repo, &["commit", "--allow-empty", "-m", "head"])?;
    for (ordinal, text) in ["root", "first", "stopped", "last"].iter().enumerate() {
        fs::write(repo.join("file.txt"), format!("{text}\n"))?;
        fs::write(
            repo.join("space.txt"),
            if ordinal == 3 { "a b\n" } else { "ab\n" },
        )?;
        git(repo, &["add", "."])?;
        let tree = git(repo, &["write-tree"])?;
        let commit = git(repo, &["commit-tree", &tree, "-p", "HEAD", "-m", text])?;
        git(
            repo,
            &[
                "update-ref",
                &checkpoint_ref_for_scope("scope", ordinal as u64),
                &commit,
            ],
        )?;
    }
    fs::write(repo.join("file.txt"), "working copy\n")?;
    Ok(())
}

#[test]
fn reads_real_checkpoints_and_prior_scope_ordinal() -> TestResult {
    let (_fixture, db, repo) = setup()?;
    history(&repo)?;
    let mut input = json!({"threadId":"t","fromTurnCount":1,"toTurnCount":2});
    let turn = dispatch(TURN, &input, &db)?;
    let patch = turn["diff"].as_str().ok_or("no patch")?;
    assert!(patch.contains("-stopped\n+last"), "{patch}");
    assert!(!patch.contains("space.txt"));
    assert_eq!(
        turn,
        json!({"threadId":"t","fromTurnCount":1,"toTurnCount":2,"diff":patch})
    );
    input["ignoreWhitespace"] = json!(false);
    let full = dispatch(FULL, &input, &db)?;
    let patch = full["diff"].as_str().ok_or("no patch")?;
    assert!(
        patch.contains("-root\n+last") && patch.contains("space.txt"),
        "{patch}"
    );
    assert_eq!(full["fromTurnCount"], 0);
    git(
        &repo,
        &["update-ref", "-d", &checkpoint_ref_for_scope("scope", 0)],
    )?;
    assert!(dispatch(FULL, &input, &db).is_err());
    Ok(())
}

#[test]
fn uses_linked_turn_start_and_excludes_fetched_changes() -> TestResult {
    let (_fixture, db, repo) = setup()?;
    history(&repo)?;
    let prior = checkpoint_ref_for_scope("scope", 2);
    let current = checkpoint_ref_for_scope("scope", 3);
    git(&repo, &["add", "file.txt"])?;
    let tree = git(&repo, &["write-tree"])?;
    let start = git(
        &repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            "HEAD",
            "-p",
            &prior,
            "-m",
            "begin",
        ],
    )?;
    fs::write(repo.join("imported.txt"), "import\n")?;
    git(&repo, &["add", "imported.txt"])?;
    let tree = git(&repo, &["write-tree"])?;
    let fetched = git(&repo, &["commit-tree", &tree, "-p", "HEAD", "-m", "import"])?;
    git(
        &repo,
        &[
            "update-ref",
            "--create-reflog",
            "-m",
            "fetch",
            "refs/remotes/origin/main",
            &fetched,
        ],
    )?;
    fs::write(repo.join("file.txt"), "edited\n")?;
    git(&repo, &["add", "file.txt"])?;
    let tree = git(&repo, &["write-tree"])?;
    let end = git(
        &repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &fetched,
            "-p",
            &start,
            "-m",
            "end",
        ],
    )?;
    git(&repo, &["update-ref", &current, &end])?;
    let result = dispatch(
        TURN,
        &json!({"threadId":"t","fromTurnCount":1,"toTurnCount":2}),
        &db,
    )?;
    let patch = result["diff"].as_str().ok_or("no patch")?;
    assert!(patch.contains("-working copy\n+edited"), "{patch}");
    assert!(!patch.contains("imported.txt"), "{patch}");
    Ok(())
}

#[test]
fn accepts_only_linked_worktrees_of_the_thread_project() -> TestResult {
    let (fixture, db, repo) = setup()?;
    history(&repo)?;
    let linked = fixture.0.join("linked");
    let target = linked.to_str().ok_or("bad path")?.to_owned();
    git(&repo, &["worktree", "add", "--detach", "../linked", "HEAD"])?;
    db.submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_checkpoint_scopes
             SET payload_json=json_object('cwd',?1)",
            [&target],
        )?;
        tx.execute(
            "UPDATE orchestration_v2_projection_threads
             SET payload_json=json_object('worktreePath',?1)",
            [&target],
        )?;
        Ok(())
    })?;
    let input = json!({"threadId":"t","toTurnCount":2});
    let diff = dispatch(FULL, &input, &db)?;
    assert!(
        diff["diff"]
            .as_str()
            .is_some_and(|s| s.contains("-root\n+last"))
    );
    db.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_threads SET payload_json='{}'",
            [],
        )?;
        Ok(())
    })?;
    assert!(matches!(
        dispatch(FULL, &input, &db),
        Err(GatewayError::Forbidden { .. })
    ));
    Ok(())
}

#[test]
fn rejects_unavailable_or_untrusted_context() -> TestResult {
    let (fixture, db, repo) = setup()?;
    let input = json!({"threadId":"t","toTurnCount":2,"cwd":repo});
    assert!(dispatch(FULL, &input, &db).is_err());
    history(&repo)?;
    for sql in [
        "UPDATE orchestration_v2_projection_runs SET status='stopped' WHERE run_id='3'",
        "UPDATE orchestration_v2_projection_checkpoints SET status='failed' WHERE checkpoint_id='3'",
        "UPDATE orchestration_v2_projection_checkpoints SET payload_json='{\"ref\":\"HEAD\"}' WHERE checkpoint_id='3'",
        "UPDATE projection_projects SET deleted_at='now'",
    ] {
        db.submit_write(move |tx| {
            tx.execute(sql, [])?;
            Ok(())
        })?;
        assert!(dispatch(FULL, &input, &db).is_err(), "{sql}");
        db.submit_write(move |tx| {
            tx.execute_batch(
                "UPDATE orchestration_v2_projection_runs SET status='completed' WHERE run_id='3';
                UPDATE projection_projects SET deleted_at=NULL;",
            )?;
            tx.execute(
                "UPDATE orchestration_v2_projection_checkpoints
             SET status='ready',payload_json=json_object('ref',?1) WHERE checkpoint_id='3'",
                [checkpoint_ref_for_scope("scope", 3)],
            )?;
            Ok(())
        })?;
    }
    let outside = fixture.0.to_string_lossy().into_owned();
    db.submit_write(move |tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_checkpoint_scopes
             SET payload_json=json_object('cwd',?1)",
            [outside],
        )?;
        Ok(())
    })?;
    assert!(matches!(
        dispatch(FULL, &input, &db),
        Err(GatewayError::Forbidden { .. })
    ));
    Ok(())
}
