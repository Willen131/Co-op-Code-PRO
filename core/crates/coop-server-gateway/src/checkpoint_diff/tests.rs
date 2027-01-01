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
    let dir = std::env::temp_dir().join(format!("checkpoint-diff-{}", crate::auth::random_hex(12)));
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
fn single_turn_uses_summary_baseline_after_gaps_and_rollback() -> TestResult {
    let (_fixture, db, repo) = setup()?;
    git(&repo, &["init", "-b", "main"])?;
    git(&repo, &["commit", "--allow-empty", "-m", "head"])?;
    db.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET status='interrupted' WHERE run_id='2';
             DELETE FROM orchestration_v2_projection_checkpoints WHERE checkpoint_id='2';
             UPDATE orchestration_v2_projection_checkpoints SET app_run_ordinal=3 WHERE checkpoint_id='3';",
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_checkpoints
             (checkpoint_id,thread_id,scope_id,node_id,ordinal_within_scope,status,captured_at,payload_json)
             VALUES ('base','t','scope','node',0,'ready','now',json_object('ref',?1))",
            [checkpoint_ref_for_scope("scope", 0)],
        )?;
        Ok(())
    })?;
    let snapshot = |ordinal| -> TestResult {
        git(&repo, &["add", "-A"])?;
        let tree = git(&repo, &["write-tree"])?;
        let id = git(
            &repo,
            &["commit-tree", &tree, "-p", "HEAD", "-m", "snapshot"],
        )?;
        git(
            &repo,
            &[
                "update-ref",
                &checkpoint_ref_for_scope("scope", ordinal),
                &id,
            ],
        )?;
        Ok(())
    };
    let check = |baseline, to: u64, files: usize| -> TestResult<String> {
        let input = json!({"threadId":"t","fromTurnCount":to - 1,"toTurnCount":to});
        let result = dispatch(TURN, &input, &db)?;
        assert_eq!(result["fromTurnCount"], to - 1);
        let patch = result["diff"].as_str().ok_or("no patch")?;
        let from_ref = checkpoint_ref_for_scope("scope", baseline);
        let to_ref = checkpoint_ref_for_scope("scope", to);
        let expected = git(&repo, &["diff", "--find-renames", &from_ref, &to_ref, "--"])?;
        assert_eq!(patch.trim_end(), expected);
        assert_eq!(patch.matches("diff --git ").count(), files);
        Ok(patch.to_owned())
    };
    snapshot(0)?;
    let path = repo.join(" 中文 文件.txt");
    fs::write(&path, "first\n")?;
    snapshot(1)?;
    assert!(check(0, 1, 1)?.contains("+first"));
    fs::rename(&path, repo.join("new.txt"))?;
    snapshot(3)?;
    assert!(check(1, 3, 1)?.contains("rename to new.txt"));

    db.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET status='rolled_back' WHERE run_id='3';
             INSERT INTO orchestration_v2_projection_runs
             (run_id,thread_id,ordinal,provider,status,requested_at,payload_json)
             VALUES ('8','t',8,'codex','completed','now','{}');",
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_checkpoints
             (checkpoint_id,thread_id,scope_id,run_id,node_id,ordinal_within_scope,
              app_run_ordinal,status,captured_at,payload_json)
             VALUES ('8','t','scope','8','node',8,8,'ready','now',json_object('ref',?1))",
            [checkpoint_ref_for_scope("scope", 8)],
        )?;
        Ok(())
    })?;
    fs::rename(repo.join("new.txt"), &path)?;
    fs::write(path, "first\nnext\n")?;
    fs::write(repo.join("data.bin"), b"a\0b")?;
    snapshot(8)?;
    let patch = check(1, 8, 2)?;
    assert!(patch.contains("+next") && patch.contains("data.bin"));
    assert!(!patch.contains("new.txt"));
    assert!(context(&db, "t", 3, 8).is_err());
    assert_eq!(
        context(&db, "t", 1, 8)?.from,
        checkpoint_ref_for_scope("scope", 1)
    );
    Ok(())
}

#[test]
fn adjacent_baseline_stays_in_scope_and_rejects_invalid_refs() -> TestResult {
    let (_fixture, db, _) = setup()?;
    db.submit_write(|tx| {
        tx.execute_batch(
            "INSERT INTO orchestration_v2_projection_checkpoint_scopes
             (scope_id,thread_id,node_id,kind,ordinal_within_parent,advances_app_run_count,created_at,payload_json)
             SELECT 'other',thread_id,node_id,kind,1,1,created_at,payload_json
             FROM orchestration_v2_projection_checkpoint_scopes WHERE scope_id='scope';",
        )?;
        tx.execute(
            "UPDATE orchestration_v2_projection_checkpoints SET scope_id='other',payload_json=json_object('ref',?1)
             WHERE checkpoint_id='3'",
            [checkpoint_ref_for_scope("other", 3)],
        )?;
        Ok(())
    })?;
    assert!(context(&db, "t", 1, 2).is_err());
    db.submit_write(|tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_checkpoints
             (checkpoint_id,thread_id,scope_id,node_id,ordinal_within_scope,status,captured_at,payload_json)
             VALUES ('base','t','other','node',0,'ready','now',json_object('ref',?1))",
            [checkpoint_ref_for_scope("other", 0)],
        )?;
        Ok(())
    })?;
    assert_eq!(
        context(&db, "t", 1, 2)?.from,
        checkpoint_ref_for_scope("other", 0)
    );
    db.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_checkpoints SET payload_json=json_object('ref','HEAD')
             WHERE checkpoint_id='base'",
            [],
        )?;
        Ok(())
    })?;
    assert!(context(&db, "t", 1, 2).is_err());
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
fn directly_registered_worktree_checks_both_git_pointers() -> TestResult {
    let (fixture, db, repo) = setup()?;
    history(&repo)?;
    let linked = fixture.0.join("中文 工作树");
    git(
        &repo,
        &["worktree", "add", "--detach", "../中文 工作树", "HEAD"],
    )?;
    let admin = fs::read_dir(repo.join(".git/worktrees"))?
        .next()
        .ok_or("missing worktree registration")??
        .path();
    let subdir = linked.join("子 目录");
    fs::create_dir(&subdir)?;
    let root = linked.to_str().ok_or("invalid checkout path")?.to_owned();
    let cwd = subdir.to_str().ok_or("invalid scope path")?.to_owned();
    db.submit_write(move |tx| {
        tx.execute(
            "UPDATE projection_projects SET workspace_root=?1 WHERE project_id='p'",
            [root],
        )?;
        tx.execute(
            "UPDATE orchestration_v2_projection_checkpoint_scopes
             SET payload_json=json_object('cwd',?1) WHERE scope_id='scope'",
            [cwd],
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

    for (file, invalid) in [("gitdir", "../../HEAD"), ("commondir", ".")] {
        let path = admin.join(file);
        let original = fs::read(&path)?;
        fs::write(&path, invalid)?;
        assert!(
            matches!(
                dispatch(FULL, &input, &db),
                Err(GatewayError::Forbidden { .. })
            ),
            "{file}"
        );
        fs::write(path, original)?;
    }
    // Both backlinks still resolve after relocating the registration outside worktrees.
    let misplaced = repo.join(".git/other/feature");
    fs::create_dir(repo.join(".git/other"))?;
    fs::rename(&admin, &misplaced)?;
    fs::write(
        linked.join(".git"),
        format!("gitdir: {}", misplaced.display()),
    )?;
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
