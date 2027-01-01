use super::*;

#[tokio::test]
async fn rewind_compensates_the_linked_index_and_exact_worktree_bytes() -> TestResult {
    let temp = TempDir::new("rewind")?;
    let repo = temp.path().join("repo");
    fs::create_dir(&repo)?;
    init_repo(&repo)?;
    git_cmd(&repo, &["worktree", "add", "-b", "side", "../side"])?;
    let side = temp.path().join("side");
    let engine = VcsEngine::new();
    let git = VcsEngine::resolve_git_dir_layout(&side)?.git_dir;
    let main_index = fs::read(repo.join(".git/index"))?;
    fs::create_dir(side.join("nested"))?;
    fs::write(side.join("nested/old"), b"old")?;
    let cp = engine.capture_checkpoint(&side, "scope", 0).await?;
    fs::remove_file(side.join("nested/old"))?;
    fs::remove_dir(side.join("nested"))?;
    fs::write(side.join("README.md"), b"staged\n")?;
    git_cmd(&side, &["add", "README.md"])?;
    fs::write(side.join("README.md"), b"unstaged\r\nmixed\n")?;
    fs::write(side.join("new"), b"\0\xff")?;
    let index = fs::read(git.join("index"))?;

    for cancel in [true, false] {
        let mut plan = engine.prepare_rewind(&side, &cp.checkpoint_ref).await?;
        assert_eq!(fs::read(git.join("index"))?, index);
        assert!(
            engine
                .prepare_rewind(&side, &cp.checkpoint_ref)
                .await
                .is_err()
        );
        assert!(side.join("new").exists());
        plan.apply()?;
        assert_eq!(fs::read(side.join("nested/old"))?, b"old");
        assert_eq!(fs::read_to_string(side.join("README.md"))?.trim(), "hello");
        assert!(!side.join("new").exists());
        assert!(git_cmd(&side, &["diff", "--cached", "--name-only"])?.is_empty());
        if cancel {
            drop(plan);
        } else {
            plan.compensate()?;
        }
        assert!(!side.join("nested/old").exists());
        assert!(!side.join("nested").exists());
        assert_eq!(fs::read(side.join("README.md"))?, b"unstaged\r\nmixed\n");
        assert_eq!(fs::read(side.join("new"))?, b"\0\xff");
        assert_eq!(fs::read(git.join("index"))?, index);
        assert_eq!(fs::read(repo.join(".git/index"))?, main_index);
        assert!(!git.join("index.lock").exists());
        assert!(!fs::read_dir(&git)?.flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("coop-pre-rewind-")
        }));
    }
    let mut plan = engine.prepare_rewind(&side, &cp.checkpoint_ref).await?;
    plan.apply()?;
    plan.commit();
    assert_eq!(fs::read(side.join("nested/old"))?, b"old");
    assert!(!side.join("new").exists());
    assert!(!git.join("index.lock").exists());
    Ok(())
}

#[tokio::test]
async fn rewind_ignores_unrelated_edits_and_retains_conflicting_backup() -> TestResult {
    let temp = TempDir::new("rewind-conflict")?;
    let repo = temp.path();
    init_repo(repo)?;
    let engine = VcsEngine::new();
    let cp = engine.capture_checkpoint(repo, "scope", 0).await?;
    fs::write(repo.join("README.md"), b"before")?;
    fs::write(repo.join("new"), b"local")?;
    let mut plan = engine.prepare_rewind(repo, &cp.checkpoint_ref).await?;
    plan.apply()?;
    fs::write(repo.join("README.md"), b"edited while waiting")?;
    fs::write(repo.join("unrelated"), b"newer")?;
    let error = plan.compensate().err().ok_or("expected conflict")?;
    let VcsError::InvalidPath { path, .. } = error else {
        return Err(error.into());
    };
    assert_eq!(
        fs::read(Path::new(&path).join("before/worktree/README.md"))?,
        b"before"
    );
    assert_eq!(fs::read(repo.join("README.md"))?, b"edited while waiting");
    assert_eq!(fs::read(repo.join("new"))?, b"local");
    assert_eq!(fs::read(repo.join("unrelated"))?, b"newer");
    Ok(())
}

#[tokio::test]
async fn rewind_refuses_ignored_collisions_and_compensates_partial_writes() -> TestResult {
    let temp = TempDir::new("rewind-partial")?;
    let repo = temp.path();
    init_repo(repo)?;
    let engine = VcsEngine::new();
    fs::write(repo.join("secret"), b"old")?;
    let cp = engine.capture_checkpoint(repo, "scope", 0).await?;
    fs::write(repo.join(".git/info/exclude"), b"secret\n")?;
    fs::write(repo.join("secret"), b"private")?;
    fs::write(repo.join("README.md"), b"original")?;
    let index = fs::read(repo.join(".git/index"))?;
    assert!(
        engine
            .prepare_rewind(repo, &cp.checkpoint_ref)
            .await
            .is_err()
    );
    assert_eq!(fs::read(repo.join("secret"))?, b"private");
    fs::write(repo.join(".git/info/exclude"), b"")?;
    let mut plan = engine.prepare_rewind(repo, &cp.checkpoint_ref).await?;
    fs::write(repo.join("secret"), b"changed after preflight")?;
    assert!(plan.apply().is_err());
    assert_eq!(fs::read_to_string(repo.join("README.md"))?.trim(), "hello");
    plan.compensate()?;
    assert_eq!(fs::read(repo.join("README.md"))?, b"original");
    assert_eq!(fs::read(repo.join("secret"))?, b"changed after preflight");
    assert_eq!(fs::read(repo.join(".git/index"))?, index);
    Ok(())
}

#[tokio::test]
async fn rewind_refuses_hidden_entries_and_preserves_replaced_refs() -> TestResult {
    let temp = TempDir::new("rewind-hidden")?;
    let repo = temp.path();
    init_repo(repo)?;
    let engine = VcsEngine::new();
    let cp = engine.capture_checkpoint(repo, "scope", 1).await?;
    git_cmd(repo, &["update-index", "--assume-unchanged", "README.md"])?;
    fs::write(repo.join("README.md"), "hidden")?;
    assert!(
        engine
            .prepare_rewind(repo, &cp.checkpoint_ref)
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(repo.join("README.md"))?, "hidden");
    assert!(!repo.join(".git/index.lock").exists());
    git_cmd(
        repo,
        &["update-index", "--no-assume-unchanged", "README.md"],
    )?;
    let next = engine.capture_checkpoint(repo, "scope", 1).await?;
    assert_ne!(cp.commit_oid, next.commit_oid);
    assert!(
        engine
            .delete_checkpoint_ref_if_matches(repo, "scope", 1, &cp.commit_oid)
            .await
            .is_err()
    );
    assert_eq!(
        git_cmd(repo, &["rev-parse", &cp.checkpoint_ref])?,
        next.commit_oid
    );
    Ok(())
}

#[tokio::test]
async fn whole_tree_rewind_preserves_exact_bytes_and_excludes_ignored_files() -> TestResult {
    let temp = TempDir::new("rewind-whole")?;
    let repo = temp.path();
    init_repo(repo)?;
    let engine = VcsEngine::new();
    fs::write(repo.join(".gitignore"), b"secret\n")?;
    fs::write(repo.join("restored"), b"target")?;
    let cp = engine.capture_checkpoint(repo, "scope", 0).await?;
    fs::remove_file(repo.join("restored"))?;
    fs::write(repo.join(".gitignore"), b"secret\n*.bak\n")?;
    fs::write(repo.join("secret"), b"private")?;
    fs::write(repo.join("README.md"), b"staged")?;
    git_cmd(repo, &["add", "README.md"])?;
    fs::write(repo.join("README.md"), b"local\r\nmixed\n")?;
    fs::write(repo.join("untracked"), b"\x00\xff")?;
    let index = fs::read(repo.join(".git/index"))?;
    let mut plan = engine.prepare_rewind(repo, &cp.checkpoint_ref).await?;
    let backup = fs::read_dir(repo.join(".git"))?
        .filter_map(|e| e.ok())
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("coop-pre-rewind-")
        })
        .ok_or("missing preflight directory")?
        .path()
        .join("before");
    assert_eq!(fs::read(backup.join("index"))?, index);
    assert_eq!(
        fs::read(backup.join("worktree/README.md"))?,
        b"local\r\nmixed\n"
    );
    assert_eq!(fs::read(backup.join("worktree/untracked"))?, b"\x00\xff");
    assert!(!backup.join("worktree/secret").exists());
    plan.apply()?;
    assert_eq!(fs::read(repo.join("restored"))?, b"target");
    assert!(!repo.join("untracked").exists());
    assert_eq!(fs::read(repo.join("secret"))?, b"private");
    plan.compensate()?;
    assert_eq!(fs::read(repo.join(".git/index"))?, index);
    assert_eq!(fs::read(repo.join("README.md"))?, b"local\r\nmixed\n");
    assert_eq!(fs::read(repo.join("untracked"))?, b"\x00\xff");
    assert_eq!(fs::read(repo.join(".gitignore"))?, b"secret\n*.bak\n");
    assert!(!repo.join("restored").exists());
    assert!(!backup.exists());
    engine.restore_checkpoint(repo, &cp.checkpoint_ref).await?;
    assert_eq!(fs::read(repo.join("restored"))?, b"target");
    assert_eq!(fs::read(repo.join("secret"))?, b"private");
    Ok(())
}

#[tokio::test]
async fn rewind_large_path_set_uses_the_whole_tree_without_an_argv_limit() -> TestResult {
    let temp = TempDir::new("rewind-many")?;
    let repo = temp.path();
    init_repo(repo)?;
    let engine = VcsEngine::new();
    let cp = engine.capture_checkpoint(repo, "scope", 0).await?;
    for n in 0..513 {
        fs::write(repo.join(format!("entry-{n:04}")), n.to_string())?;
    }
    let mut plan = engine.prepare_rewind(repo, &cp.checkpoint_ref).await?;
    plan.apply()?;
    assert_eq!(fs::read_dir(repo)?.count(), 2);
    plan.compensate()?;
    for n in 0..513 {
        assert_eq!(
            fs::read_to_string(repo.join(format!("entry-{n:04}")))?,
            n.to_string()
        );
    }
    Ok(())
}

#[tokio::test]
async fn rewind_can_replace_and_delete_readonly_files_and_restore_their_attributes() -> TestResult {
    let temp = TempDir::new("rewind-readonly")?;
    let repo = temp.path();
    init_repo(repo)?;
    let engine = VcsEngine::new();
    let cp = engine.capture_checkpoint(repo, "scope", 0).await?;
    for name in ["README.md", "new"] {
        let path = repo.join(name);
        fs::write(&path, b"before")?;
        let mut permissions = fs::metadata(&path)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions)?;
    }
    let mut plan = engine.prepare_rewind(repo, &cp.checkpoint_ref).await?;
    plan.apply()?;
    assert_eq!(fs::read_to_string(repo.join("README.md"))?.trim(), "hello");
    assert!(!repo.join("new").exists());
    plan.compensate()?;
    for name in ["README.md", "new"] {
        let path = repo.join(name);
        assert_eq!(fs::read(&path)?, b"before");
        assert!(fs::metadata(path)?.permissions().readonly());
    }
    let mut plan = engine.prepare_rewind(repo, &cp.checkpoint_ref).await?;
    plan.apply()?;
    plan.commit();
    assert!(!fs::read_dir(repo.join(".git"))?.flatten().any(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with("coop-pre-rewind-")
    }));
    Ok(())
}

#[tokio::test]
async fn git_children_disable_hooks_prompts_and_lazy_fetches() -> TestResult {
    let temp = TempDir::new("git-env")?;
    let repo = temp.path();
    init_repo(repo)?;
    git_cmd(repo, &["config", "core.hooksPath", "untrusted-hooks"])?;
    let hooks = repo.join("untrusted-hooks");
    fs::create_dir(&hooks)?;
    let hook = hooks.join("reference-transaction");
    fs::write(&hook, b"#!/bin/sh\necho fired >hook-fired\nexit 1\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    }
    let engine = VcsEngine::new();
    engine.capture_checkpoint(repo, "scope", 0).await?;
    assert!(!repo.join("hook-fired").exists());
    let args = ["-c", r#"alias.coop-env=!echo "$GIT_TERMINAL_PROMPT $GIT_NO_LAZY_FETCH" && git config --get core.hooksPath"#, "coop-env"].map(String::from);
    let result = engine.runner.run_git(repo, &args, &[], false).await?;
    assert_eq!(
        result
            .stdout_str("git environment")?
            .lines()
            .collect::<Vec<_>>(),
        ["0 1", "/dev/null"]
    );
    Ok(())
}
