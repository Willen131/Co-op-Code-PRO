use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use coop_vcs::{VcsEngine, checkpoint_ref_for_scope};
use sha2::{Digest, Sha256};

type TestResult = Result<(), Box<dyn Error>>;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Result<Self, Box<dyn Error>> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "coop-vcs-stress-{tag}-{}-{seq}",
            std::process::id()
        ));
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

fn git_ok(cwd: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let out = Command::new("git").arg("-C").arg(cwd).args(args).output()?;
    if !out.status.success() {
        return Err(format!(
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn init_autocrlf_repo(dir: &Path) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(dir)?;
    git_ok(dir, &["init", "-b", "main"])?;
    git_ok(dir, &["config", "user.name", "Stress Tester"])?;
    git_ok(dir, &["config", "user.email", "stress@example.com"])?;
    git_ok(dir, &["config", "core.autocrlf", "true"])?;
    Ok(())
}

fn file_sha256_and_mtime(path: &Path) -> Result<([u8; 32], SystemTime), Box<dyn Error>> {
    let bytes = fs::read(path)?;
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    let mtime = fs::metadata(path)?.modified()?;
    Ok((digest, mtime))
}

fn assert_no_checkpoint_leftovers(repo: &Path) -> TestResult {
    for entry in fs::read_dir(repo.join(".git"))? {
        let name = entry?.file_name().to_string_lossy().to_string();
        assert!(
            !name.starts_with("coop-checkpoint-index-"),
            "leftover temp index: {name}"
        );
    }
    for entry in fs::read_dir(repo.join(".git").join("objects"))? {
        let name = entry?.file_name().to_string_lossy().to_string();
        assert!(
            !name.starts_with("tmp_objdir-coop-checkpoint-"),
            "leftover quarantine dir: {name}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn autocrlf_true_zero_false_positive_dirty_and_index_untouched() -> TestResult {
    let tmp = TempDir::new("autocrlf")?;
    let repo = tmp.path().join("repo");
    init_autocrlf_repo(&repo)?;

    let files = [
        ("README.md", "line one\r\nline two\r\nline three\r\n"),
        ("src/app.rs", "fn main() {\r\n    println!(\"hi\");\r\n}\r\n"),
        ("docs/my notes.txt", "alpha\r\nbeta\r\ngamma\r\n"),
    ];
    for (rel, content) in files {
        let full = repo.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&full, content)?;
    }
    git_ok(&repo, &["add", "-A"])?;
    git_ok(&repo, &["commit", "-m", "initial crlf files"])?;

    // Force fresh checkout under core.autocrlf=true and verify CRLF bytes on disk.
    for (rel, _) in files {
        fs::remove_file(repo.join(rel))?;
    }
    git_ok(&repo, &["checkout", "--", "."])?;
    for (rel, _) in files {
        let raw = fs::read(repo.join(rel))?;
        assert!(
            raw.windows(2).any(|w| w == b"\r\n"),
            "{rel} should have CRLF line endings on disk under core.autocrlf=true"
        );
    }

    let index_path = repo.join(".git").join("index");
    let (hash_before, mtime_before) = file_sha256_and_mtime(&index_path)?;

    let engine = VcsEngine::new();
    let status_before = engine.read_porcelain_status(&repo).await?;
    assert!(
        !status_before.is_dirty(),
        "expected 0 false-positive dirty files before checkpoint, got: {:?}",
        status_before.entries
    );

    let scope = "crlf-zero-dirty-scope";
    let mut last_ref = String::new();
    for ordinal in 1..=3 {
        let cp = engine.capture_checkpoint(&repo, scope, ordinal).await?;
        assert_eq!(cp.checkpoint_ref, checkpoint_ref_for_scope(scope, ordinal));
        last_ref = cp.checkpoint_ref;

        let status_after = engine.read_porcelain_status(&repo).await?;
        assert!(
            !status_after.is_dirty(),
            "false-positive dirty files after checkpoint {ordinal}: {:?}",
            status_after.entries
        );
        let (hash_after, mtime_after) = file_sha256_and_mtime(&index_path)?;
        assert_eq!(hash_before, hash_after, "real .git/index hash mutated");
        assert_eq!(mtime_before, mtime_after, "real .git/index mtime mutated");
    }

    assert_no_checkpoint_leftovers(&repo)?;

    // Restoring a clean checkpoint must also leave zero false-positive dirty files.
    engine.restore_checkpoint(&repo, &last_ref).await?;
    let status_restored = engine.read_porcelain_status(&repo).await?;
    assert!(
        !status_restored.is_dirty(),
        "false-positive dirty files after restore: {:?}",
        status_restored.entries
    );
    Ok(())
}

#[tokio::test]
async fn isolated_index_preserves_staged_changes_across_checkpoints_diff_and_restore() -> TestResult {
    let tmp = TempDir::new("isolated-index")?;
    let repo = tmp.path().join("repo");
    init_autocrlf_repo(&repo)?;

    fs::write(repo.join("work.txt"), "base-line\r\n")?;
    git_ok(&repo, &["add", "work.txt"])?;
    git_ok(&repo, &["commit", "-m", "base"])?;

    // Stage ONLY staged.txt in user's real .git/index.
    fs::write(repo.join("staged.txt"), "staged-v1\r\n")?;
    git_ok(&repo, &["add", "staged.txt"])?;
    let index_path = repo.join(".git").join("index");
    let (index_hash_initial, index_mtime_initial) = file_sha256_and_mtime(&index_path)?;

    // Modify unstaged work.txt before ordinal 1.
    fs::write(repo.join("work.txt"), "base-line\r\nordinal-1-edit\r\n")?;
    let engine = VcsEngine::new();
    let scope = "isolated-index-scope";
    let cp1 = engine.capture_checkpoint(&repo, scope, 1).await?;

    let cached_after_cp1 = git_ok(&repo, &["diff", "--cached", "--name-only"])?;
    assert_eq!(cached_after_cp1, "staged.txt");
    let (hash_after_cp1, mtime_after_cp1) = file_sha256_and_mtime(&index_path)?;
    assert_eq!(index_hash_initial, hash_after_cp1);
    assert_eq!(index_mtime_initial, mtime_after_cp1);

    // Further modify unstaged work.txt and add an untracked file before ordinal 2.
    fs::write(
        repo.join("work.txt"),
        "base-line\r\nordinal-1-edit\r\nordinal-2-edit\r\n",
    )?;
    fs::write(repo.join("untracked_v2.txt"), "only-in-ordinal-2\r\n")?;
    let cp2 = engine.capture_checkpoint(&repo, scope, 2).await?;

    let cached_after_cp2 = git_ok(&repo, &["diff", "--cached", "--name-only"])?;
    assert_eq!(
        cached_after_cp2, "staged.txt",
        "real .git/index must still have ONLY staged.txt staged"
    );
    let (hash_after_cp2, mtime_after_cp2) = file_sha256_and_mtime(&index_path)?;
    assert_eq!(index_hash_initial, hash_after_cp2);
    assert_eq!(index_mtime_initial, mtime_after_cp2);

    let diff = engine
        .diff_checkpoints(&repo, &cp1.checkpoint_ref, &cp2.checkpoint_ref)
        .await?;
    let diff_paths: Vec<&str> = diff.files.iter().map(|f| f.path.as_str()).collect();
    assert!(diff_paths.contains(&"work.txt"), "diff missing work.txt: {diff_paths:?}");
    assert!(
        diff_paths.contains(&"untracked_v2.txt"),
        "diff missing untracked_v2.txt: {diff_paths:?}"
    );
    assert!(
        !diff_paths.contains(&"staged.txt"),
        "unchanged staged.txt should not appear in cp1..cp2 diff: {diff_paths:?}"
    );
    assert!(diff.total_insertions >= 2);

    engine.restore_checkpoint(&repo, &cp1.checkpoint_ref).await?;
    let restored_work = fs::read_to_string(repo.join("work.txt"))?.replace("\r\n", "\n");
    assert_eq!(restored_work, "base-line\nordinal-1-edit\n");
    let restored_staged = fs::read_to_string(repo.join("staged.txt"))?.replace("\r\n", "\n");
    assert_eq!(restored_staged, "staged-v1\n");
    assert!(!repo.join("untracked_v2.txt").exists());
    assert_no_checkpoint_leftovers(&repo)?;
    Ok(())
}

fn create_dir_link(link: &Path, target: &Path) -> Result<(), Box<dyn Error>> {
    #[cfg(windows)]
    {
        let out = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()?;
        if !out.status.success() {
            return Err(format!(
                "mklink /J failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )
            .into());
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }
}

fn try_create_file_symlink(link: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
}

#[tokio::test]
async fn sync_dirty_worktree_rejects_symlink_and_junction_escapes() -> TestResult {
    let tmp = TempDir::new("symlink-escape")?;
    let parent = tmp.path().join("parent");
    let child = tmp.path().join("child");
    let outside_src = tmp.path().join("outside_src");
    let outside_dst = tmp.path().join("outside_dst");
    fs::create_dir_all(&outside_src)?;
    fs::create_dir_all(&outside_dst)?;
    fs::write(outside_src.join("secret.txt"), "top-secret-outside-repo\n")?;

    init_autocrlf_repo(&parent)?;
    fs::write(parent.join("tracked.txt"), "initial\r\n")?;
    git_ok(&parent, &["add", "tracked.txt"])?;
    git_ok(&parent, &["commit", "-m", "initial"])?;

    let child_str = child
        .to_str()
        .ok_or("child worktree path is not valid utf-8")?;
    git_ok(&parent, &["worktree", "add", "-b", "child-wt", child_str])?;

    // 1. Source escape via directory junction / symlink pointing outside parent repo.
    create_dir_link(&parent.join("escape_src"), &outside_src)?;

    // 2. Destination escape: child/escape_dst points outside child worktree.
    fs::create_dir_all(parent.join("escape_dst"))?;
    fs::write(parent.join("escape_dst").join("payload.txt"), "do-not-escape\n")?;
    create_dir_link(&child.join("escape_dst"), &outside_dst)?;

    // 3. Optional file symlink escape (always tested on Unix, and on Windows if allowed).
    let file_link_created =
        try_create_file_symlink(&parent.join("evil_file_link.txt"), &outside_src.join("secret.txt"));

    // 4. Legitimate dirty change to confirm normal files still sync cleanly.
    fs::write(parent.join("legit.txt"), "safe-content\n")?;

    let engine = VcsEngine::new();
    let report = engine.sync_dirty_worktree(&parent, &child).await?;

    assert!(
        report.synced_files.iter().any(|p| p == "legit.txt"),
        "expected legit.txt to sync, got: {:?}",
        report.synced_files
    );
    assert_eq!(fs::read_to_string(child.join("legit.txt"))?, "safe-content\n");

    assert!(
        report
            .skipped_unsafe_files
            .iter()
            .any(|p| p == "escape_dst/payload.txt"),
        "destination junction/symlink escape must be rejected: {:?}",
        report.skipped_unsafe_files
    );
    assert!(
        !outside_dst.join("payload.txt").exists(),
        "dirty sync escaped child worktree into outside_dst!"
    );

    assert!(
        report
            .skipped_unsafe_files
            .iter()
            .any(|p| p == "escape_src" || p.starts_with("escape_src/")),
        "source junction/symlink escape must be rejected: {:?}",
        report.skipped_unsafe_files
    );
    assert!(
        !child.join("escape_src").exists(),
        "source escape entry must not be materialized in child worktree"
    );

    if file_link_created {
        assert!(
            report
                .skipped_unsafe_files
                .iter()
                .any(|p| p == "evil_file_link.txt"),
            "file symlink escape must be rejected: {:?}",
            report.skipped_unsafe_files
        );
        assert!(!child.join("evil_file_link.txt").exists());
    }
    Ok(())
}
