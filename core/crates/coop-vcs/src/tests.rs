use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::checkpoint::publish_quarantine_objects;
use crate::diff_restore::parse_raw_numstat_z;
use crate::dirty_sync::DEFAULT_DIRTY_SYNC_MAX_FILE_BYTES;
use crate::status::parse_porcelain_v2_z;
use crate::{VcsEngine, VcsError, checkpoint_ref_for_scope};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, std::io::Error> {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("coop-vcs-{prefix}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn git_cmd(cwd: &Path, args: &[&str]) -> Result<String, std::io::Error> {
    let out = Command::new("git").arg("-C").arg(cwd).args(args).output()?;
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn init_repo(dir: &Path) -> TestResult {
    git_cmd(dir, &["init", "-b", "main"])?;
    git_cmd(dir, &["config", "user.name", "Test User"])?;
    git_cmd(dir, &["config", "user.email", "test@example.com"])?;
    git_cmd(dir, &["config", "core.autocrlf", "true"])?;
    fs::write(dir.join("README.md"), "hello\n")?;
    git_cmd(dir, &["add", "README.md"])?;
    git_cmd(dir, &["commit", "-m", "initial"])?;
    Ok(())
}

#[test]
fn checkpoint_ref_matches_baseline_formula() {
    let scope_id = "scope-abc-123";
    let digest = Sha256::digest(scope_id.as_bytes());
    let mut hex = String::new();
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    let expected_key = URL_SAFE_NO_PAD.encode(&hex.as_bytes()[..32]);
    let expected = format!("refs/coop/orchestration-v2/checkpoints/{expected_key}/ordinal/7");
    assert_eq!(checkpoint_ref_for_scope(scope_id, 7), expected);
}

#[test]
fn parse_porcelain_and_numstat_handle_spaces_and_renames() -> TestResult {
    let porcelain = concat!(
        "# branch.oid 0123456789abcdef0123456789abcdef01234567\0",
        "# branch.head main\0",
        "# branch.upstream origin/main\0",
        "# branch.ab +2 -1\0",
        "1 .M N... 100644 100644 100644 aaa bbb src/my file.rs\0",
        "2 R. N... 100644 100644 100644 ccc ddd R100 new name.txt\0old name.txt\0",
        "? untracked dir/note.md\0",
    );
    let status = parse_porcelain_v2_z(porcelain);
    assert_eq!(status.branch.as_deref(), Some("main"));
    assert_eq!(status.ahead, 2);
    assert_eq!(status.behind, 1);
    assert_eq!(status.entries.len(), 3);
    assert_eq!(status.entries[0].rel_path, "src/my file.rs");
    assert_eq!(status.entries[1].rel_path, "new name.txt");
    assert_eq!(status.entries[1].orig_path.as_deref(), Some("old name.txt"));
    assert!(status.entries[2].untracked);

    let numstat = concat!(
        ":100644 100644 abc def M\0a.rs\0",
        ":000000 100644 000 abc A\0img.png\0",
        ":100644 100644 abc def R080\0old.rs\0new.rs\0",
        "3\t1\ta.rs\0-\t-\timg.png\x005\t2\t\0old.rs\0new.rs\0",
    );
    let (files, ins, del) = parse_raw_numstat_z(numstat)?;
    assert_eq!(files.len(), 3);
    assert_eq!(ins, 8);
    assert_eq!(del, 3);
    assert!(files[1].binary);
    assert_eq!(files[2].old_path.as_deref(), Some("old.rs"));
    assert_eq!(files[2].path, "new.rs");
    Ok(())
}

#[test]
fn publish_quarantine_uses_exact_pack_companion_order() -> TestResult {
    let tmp = TempDir::new("publish")?;
    let private = tmp.path().join("private");
    let shared = tmp.path().join("shared");
    fs::create_dir_all(private.join("pack"))?;
    fs::create_dir_all(private.join("ab"))?;
    fs::create_dir_all(&shared)?;

    let valid_base = format!("pack-{}", "a".repeat(40));
    for ext in [".pack", ".idx", ".rev", ".promisor", ".keep"] {
        fs::write(private.join("pack").join(format!("{valid_base}{ext}")), ext)?;
    }
    let orphan_base = format!("pack-{}", "b".repeat(40));
    fs::write(
        private.join("pack").join(format!("{orphan_base}.pack")),
        "orphan",
    )?;
    let loose_name = "c".repeat(38);
    fs::write(private.join("ab").join(&loose_name), "obj")?;
    fs::write(private.join("ab").join("not-an-object"), "skip")?;

    let published = publish_quarantine_objects(&private, &shared)?;
    let pack_order: Vec<&str> = published
        .iter()
        .filter(|s| s.starts_with("pack/"))
        .map(String::as_str)
        .collect();
    assert_eq!(
        pack_order,
        vec![
            format!("pack/{valid_base}.keep"),
            format!("pack/{valid_base}.promisor"),
            format!("pack/{valid_base}.rev"),
            format!("pack/{valid_base}.idx"),
            format!("pack/{valid_base}.pack"),
        ]
    );
    assert!(published.contains(&format!("ab/{loose_name}")));
    assert!(!shared.join("ab").join("not-an-object").exists());
    assert!(
        !shared
            .join("pack")
            .join(format!("{orphan_base}.pack"))
            .exists()
    );
    Ok(())
}

#[test]
fn fast_read_head_and_ref_supports_loose_packed_worktree_and_fallback() -> TestResult {
    let tmp = TempDir::new("fast-read")?;
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo)?;
    init_repo(&repo)?;
    let head = git_cmd(&repo, &["rev-parse", "HEAD"])?;

    let snap = VcsEngine::fast_read_head_and_ref(&repo, Some("refs/heads/main"))?;
    assert!(!snap.used_fallback);
    assert_eq!(snap.head_ref.as_deref(), Some("refs/heads/main"));
    assert_eq!(snap.head_oid.as_deref(), Some(head.as_str()));
    assert_eq!(snap.target_oid.as_deref(), Some(head.as_str()));

    git_cmd(&repo, &["branch", "packed-br"])?;
    git_cmd(&repo, &["pack-refs", "--all"])?;
    let packed_snap = VcsEngine::fast_read_head_and_ref(&repo, Some("refs/heads/packed-br"))?;
    assert!(!packed_snap.used_fallback);
    assert_eq!(packed_snap.target_oid.as_deref(), Some(head.as_str()));

    let wt = tmp.path().join("wt");
    let wt_str = wt.to_str().ok_or("non-utf8 wt path")?;
    git_cmd(&repo, &["worktree", "add", "-b", "wt-br", wt_str])?;
    let wt_snap = VcsEngine::fast_read_head_and_ref(&wt, None)?;
    assert!(!wt_snap.used_fallback);
    assert_eq!(wt_snap.head_ref.as_deref(), Some("refs/heads/wt-br"));
    assert_eq!(wt_snap.head_oid.as_deref(), Some(head.as_str()));

    let alt_file = repo
        .join(".git")
        .join("objects")
        .join("info")
        .join("alternates");
    let alt_parent = alt_file.parent().ok_or("missing alternates parent")?;
    fs::create_dir_all(alt_parent)?;
    fs::write(&alt_file, "")?;
    let fb_snap = VcsEngine::fast_read_head_and_ref(&repo, Some("refs/heads/main"))?;
    assert!(fb_snap.used_fallback);
    assert_eq!(fb_snap.head_oid.as_deref(), Some(head.as_str()));
    assert_eq!(fb_snap.head_ref.as_deref(), Some("refs/heads/main"));
    Ok(())
}

#[tokio::test]
async fn capture_diff_restore_keeps_real_index_untouched() -> TestResult {
    let tmp = TempDir::new("checkpoint")?;
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo)?;
    init_repo(&repo)?;

    let engine = VcsEngine::new();
    assert!(engine.is_git_repository(&repo).await?);
    assert!(!engine.read_porcelain_status(&repo).await?.is_dirty());

    let cp0 = engine.capture_checkpoint(&repo, "scope-1", 0).await?;

    // Stage one file in user's real index, then make an unstaged edit and untracked file.
    fs::write(repo.join("staged.txt"), "staged-content\n")?;
    git_cmd(&repo, &["add", "staged.txt"])?;
    let index_path = repo.join(".git").join("index");
    let index_before = fs::read(&index_path)?;

    fs::write(repo.join("README.md"), "hello\nworld\n")?;
    fs::write(repo.join("extra.txt"), "untracked\n")?;

    let cp1 = engine.capture_checkpoint(&repo, "scope-1", 1).await?;

    let index_after = fs::read(&index_path)?;
    assert_eq!(
        index_before, index_after,
        "real .git/index must stay untouched"
    );

    // Verify temp index and quarantine dir are cleaned up.
    for entry in fs::read_dir(repo.join(".git"))? {
        let name = entry?.file_name().to_string_lossy().to_string();
        assert!(
            !name.starts_with("coop-checkpoint-index-"),
            "leftover {name}"
        );
    }
    for entry in fs::read_dir(repo.join(".git").join("objects"))? {
        let name = entry?.file_name().to_string_lossy().to_string();
        assert!(
            !name.starts_with("tmp_objdir-coop-checkpoint-"),
            "leftover {name}"
        );
    }

    let diff = engine
        .diff_checkpoints(&repo, &cp0.checkpoint_ref, &cp1.checkpoint_ref)
        .await?;
    assert_eq!(diff.files.len(), 3);
    assert_eq!(diff.total_insertions, 3);
    assert!(diff.raw_numstat.is_empty());

    // Missing ref must return RefNotFound rather than falling back to HEAD.
    let res = engine
        .restore_checkpoint(
            &repo,
            "refs/coop/orchestration-v2/checkpoints/missing/ordinal/99",
        )
        .await;
    assert!(matches!(res, Err(VcsError::RefNotFound { .. })));

    assert!(engine.restore_checkpoint(&repo, "HEAD").await.is_err());
    let nested = repo.join("nested");
    fs::create_dir_all(&nested)?;
    fs::write(nested.join("local.txt"), "local")?;
    assert!(
        engine
            .restore_checkpoint(&nested, &cp0.checkpoint_ref)
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(nested.join("local.txt"))?, "local");
    assert_eq!(fs::read(&index_path)?, index_before);

    engine
        .restore_checkpoint(&repo, &cp0.checkpoint_ref)
        .await?;
    assert_eq!(
        fs::read_to_string(repo.join("README.md"))?.replace("\r\n", "\n"),
        "hello\n"
    );
    assert!(
        !engine.read_porcelain_status(&repo).await?.is_dirty(),
        "working tree must be clean after restore under core.autocrlf=true"
    );
    assert!(!repo.join("extra.txt").exists());
    assert!(!repo.join("staged.txt").exists());
    Ok(())
}

#[tokio::test]
async fn sync_dirty_worktree_copies_deletes_and_skips_large() -> TestResult {
    let tmp = TempDir::new("dirty-sync")?;
    let parent = tmp.path().join("parent");
    let child = tmp.path().join("child");
    fs::create_dir_all(&parent)?;
    init_repo(&parent)?;
    fs::write(parent.join("gone.txt"), "delete me\n")?;
    git_cmd(&parent, &["add", "gone.txt"])?;
    git_cmd(&parent, &["commit", "-m", "add gone"])?;

    let child_str = child.to_str().ok_or("non-utf8 child path")?;
    git_cmd(&parent, &["worktree", "add", "-b", "child-br", child_str])?;

    fs::write(parent.join("README.md"), "updated from parent\n")?;
    fs::write(parent.join("new.txt"), "new file\n")?;
    fs::remove_file(parent.join("gone.txt"))?;
    let big = vec![b'x'; (DEFAULT_DIRTY_SYNC_MAX_FILE_BYTES + 1) as usize];
    fs::write(parent.join("huge.bin"), &big)?;

    let engine = VcsEngine::new();
    let report = engine.sync_dirty_worktree(&parent, &child).await?;

    assert!(report.synced_files.contains(&"README.md".to_string()));
    assert!(report.synced_files.contains(&"new.txt".to_string()));
    assert!(report.deleted_files.contains(&"gone.txt".to_string()));
    assert!(report.skipped_large_files.contains(&"huge.bin".to_string()));
    assert_eq!(
        fs::read_to_string(child.join("README.md"))?,
        "updated from parent\n"
    );
    assert!(child.join("new.txt").exists());
    assert!(!child.join("gone.txt").exists());
    assert!(!child.join("huge.bin").exists());
    assert!(
        report
            .baseline_files
            .get("new.txt")
            .and_then(|e| e.sha256.as_ref())
            .is_some()
    );
    Ok(())
}

#[tokio::test]
async fn supports_dot_git_file_worktree_and_submodule_roots() -> TestResult {
    let tmp = TempDir::new("dot-git-file")?;
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo)?;
    init_repo(&repo)?;

    let wt = tmp.path().join("linked-wt");
    let wt_str = wt.to_str().ok_or("non-utf8 wt path")?;
    git_cmd(&repo, &["worktree", "add", "-b", "feat/wt", wt_str])?;
    assert!(wt.join(".git").is_file());
    assert!(crate::has_git_root_marker(&wt));
    assert!(VcsEngine::is_git_repository_fast(&wt));

    let layout = crate::resolve_git_dir_layout(&wt)?;
    assert!(layout.is_linked_worktree);
    assert_eq!(
        fs::canonicalize(&layout.worktree_root)?,
        fs::canonicalize(&wt)?
    );
    assert_eq!(
        fs::canonicalize(&layout.common_dir)?,
        fs::canonicalize(repo.join(".git"))?
    );
    assert_ne!(
        fs::canonicalize(&layout.git_dir)?,
        fs::canonicalize(&layout.common_dir)?
    );

    // Checkpoints work cleanly from a linked worktree root where .git is a file.
    let engine = VcsEngine::new();
    fs::write(wt.join("wt-only.txt"), "worktree change\n")?;
    let cp = engine.capture_checkpoint(&wt, "wt-scope", 0).await?;
    assert!(!cp.commit_oid.is_empty());

    // Submodule-style .git file pointing to a relative modules dir without commondir.
    let sub_root = tmp.path().join("sub-root");
    let sub_gitdir = repo.join(".git").join("modules").join("submod");
    fs::create_dir_all(&sub_root)?;
    fs::create_dir_all(&sub_gitdir)?;
    git_cmd(&sub_gitdir, &["init", "--bare"])?;
    fs::write(
        sub_root.join(".git"),
        "gitdir: ../repo/.git/modules/submod\n",
    )?;
    assert!(crate::has_git_root_marker(&sub_root));
    let sub_layout = crate::resolve_git_dir_layout(&sub_root)?;
    assert!(!sub_layout.is_linked_worktree);
    assert_eq!(
        fs::canonicalize(&sub_layout.git_dir)?,
        fs::canonicalize(&sub_gitdir)?
    );
    assert_eq!(
        fs::canonicalize(&sub_layout.common_dir)?,
        fs::canonicalize(&sub_gitdir)?
    );
    Ok(())
}

#[test]
fn loads_and_validates_coop_project_config_from_worktree_and_git_ref() -> TestResult {
    let tmp = TempDir::new("coop-config")?;
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo)?;
    init_repo(&repo)?;

    assert_eq!(crate::load_coop_project_config(&repo, None)?, None);
    assert_eq!(crate::load_coop_project_config(&repo, Some("HEAD"))?, None);

    let committed_json = r#"{
      "$schema": "https://coop.local/schema.json",
      "iconPath": "assets/logo.svg",
      "defaultThreadEnvMode": "worktree",
      "worktreeSubmodules": "top-level",
      "worktreeSparsePatternsPath": ".coop-code/sparse-checkout",
      "scripts": [
        {
          "name": "Install deps",
          "command": "pnpm install",
          "runOnWorktreeCreate": true,
          "async": false
        },
        {
          "name": "Dev server",
          "command": "pnpm dev",
          "runOnWorktreeCreate": true,
          "previewUrl": "http://127.0.0.1:5173",
          "autoOpenPreview": true
        }
      ]
    }"#;
    fs::create_dir_all(repo.join(".coop-code"))?;
    fs::write(repo.join(".coop-code/sparse-checkout"), "/apps/web/\n")?;
    fs::write(repo.join("coop-code.json"), committed_json)?;
    git_cmd(
        &repo,
        &["add", "coop-code.json", ".coop-code/sparse-checkout"],
    )?;
    git_cmd(&repo, &["commit", "-m", "add coop-code.json"])?;

    // Modify worktree file to verify git_ref reads committed blob while None reads worktree.
    fs::write(
        repo.join("coop-code.json"),
        r#"{"defaultThreadEnvMode":"local","worktreeSubmodules":"none"}"#,
    )?;

    let wt_cfg = crate::load_coop_project_config(&repo, None)?.ok_or("missing wt config")?;
    assert_eq!(
        wt_cfg.default_thread_env_mode,
        Some(crate::ThreadEnvMode::Local)
    );
    assert_eq!(
        wt_cfg.worktree_submodules,
        Some(crate::WorktreeSubmodules::None)
    );
    assert!(wt_cfg.scripts.is_empty());

    let ref_cfg =
        crate::load_coop_project_config(&repo, Some("HEAD"))?.ok_or("missing ref config")?;
    assert_eq!(
        ref_cfg.default_thread_env_mode,
        Some(crate::ThreadEnvMode::Worktree)
    );
    assert_eq!(
        ref_cfg.worktree_submodules,
        Some(crate::WorktreeSubmodules::TopLevel)
    );
    assert_eq!(
        ref_cfg.worktree_sparse_patterns_path.as_deref(),
        Some(".coop-code/sparse-checkout")
    );
    assert_eq!(ref_cfg.scripts.len(), 2);
    assert!(!ref_cfg.scripts[0].is_async());
    assert!(ref_cfg.scripts[1].is_async());
    assert_eq!(ref_cfg.worktree_create_scripts().count(), 2);

    let sparse = crate::load_sparse_patterns_from_ref(&repo, "HEAD", ".coop-code/sparse-checkout")?;
    assert_eq!(sparse.as_deref(), Some("/apps/web/\n"));

    // Reject option injection, path traversal, and invalid enums.
    assert!(crate::load_coop_project_config(&repo, Some("--exec=bad")).is_err());
    assert!(
        crate::parse_coop_project_config(r#"{"worktreeSparsePatternsPath":"../secret"}"#).is_err()
    );
    assert!(crate::parse_coop_project_config(r#"{"defaultThreadEnvMode":"invalid"}"#).is_err());
    assert!(
        crate::parse_coop_project_config(r#"{"scripts":[{"name":"","command":"echo"}]}"#).is_err()
    );
    Ok(())
}

#[tokio::test]
async fn stage3_targeted_plan_and_config_precedence() -> TestResult {
    let tmp = TempDir::new("stage3")?;
    let repo = tmp.path();
    init_repo(repo)?;
    fs::write(repo.join("t3.json"), r#"{"iconPath":"legacy.png"}"#)?;
    git_cmd(repo, &["add", "t3.json"])?;
    git_cmd(repo, &["commit", "-m", "legacy config"])?;
    for git_ref in [None, Some("HEAD")] {
        let config =
            crate::load_coop_project_config(repo, git_ref)?.ok_or("missing legacy config")?;
        assert_eq!(config.icon_path.as_deref(), Some("legacy.png"));
    }
    fs::write(repo.join("coop-code.json"), "{}")?;
    let config = crate::load_coop_project_config(repo, None)?.ok_or("missing config")?;
    assert!(config.icon_path.is_none());
    fs::write(repo.join("README.md"), "changed")?;
    let runner = crate::process::GitRunner::default();
    let (tracked, others) =
        crate::diff_restore::plan_targeted_restore(&runner, repo, "HEAD", false)
            .await
            .ok_or("expected incremental restore")?;
    assert_eq!(tracked, ["README.md"]);
    assert_eq!(others, ["coop-code.json"]);
    fs::write(repo.join(".gitignore"), "*.tmp")?;
    assert!(
        crate::diff_restore::plan_targeted_restore(&runner, repo, "HEAD", false)
            .await
            .is_none()
    );
    Ok(())
}

mod checkpoint_diff;
mod rewind;
