use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use coop_vcs::{
    CHECKPOINT_MAX_UNTRACKED_FILE_BYTES, VcsEngine, VcsError, checkpoint_ref_for_scope,
};
use sha2::{Digest, Sha256};

type TestResult = Result<(), Box<dyn Error>>;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

const STRIPPED_GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_QUARANTINE_PATH",
];

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Result<Self, Box<dyn Error>> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "coop-vcs-scratch-cap-{tag}-{}-{seq}",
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
    git_ok_with_env(cwd, args, &[])
}

fn git_ok_with_env(
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> Result<String, Box<dyn Error>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args(args).stdin(Stdio::null());
    for key in STRIPPED_GIT_ENV {
        cmd.env_remove(key);
    }
    for (key, value) in extra_env {
        cmd.env(key, value);
    }
    let out = cmd.output()?;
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

fn init_repo(dir: &Path) -> TestResult {
    fs::create_dir_all(dir)?;
    git_ok(dir, &["init", "-b", "main"])?;
    git_ok(dir, &["config", "user.name", "Test User"])?;
    git_ok(dir, &["config", "user.email", "test@example.com"])?;
    git_ok(dir, &["config", "core.autocrlf", "false"])?;
    git_ok(dir, &["config", "commit.gpgsign", "false"])?;
    fs::write(dir.join("README.md"), "base-content\n")?;
    git_ok(dir, &["add", "README.md"])?;
    git_ok(dir, &["commit", "-m", "initial"])?;
    Ok(())
}

fn scope_index_name(scope_id: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(scope_id.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2 + 6);
    for b in digest {
        hex.push(HEX[(b >> 4) as usize] as char);
        hex.push(HEX[(b & 0x0f) as usize] as char);
    }
    hex.push_str(".index");
    hex
}

fn scope_index_path(common_dir: &Path, scope_id: &str) -> PathBuf {
    common_dir
        .join("coop-checkpoint-indexes")
        .join(scope_index_name(scope_id))
}

fn list_scratch_index_names(common_dir: &Path) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let dir = common_dir.join("coop-checkpoint-indexes");
    if !dir.exists() {
        return Ok(BTreeSet::new());
    }
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(&dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.ends_with(".index") {
            names.insert(name);
        }
    }
    Ok(names)
}

fn list_git_objects(repo: &Path) -> Result<BTreeMap<String, (String, u64)>, Box<dyn Error>> {
    let raw = git_ok(repo, &["cat-file", "--batch-check", "--batch-all-objects"])?;
    let mut objects = BTreeMap::new();
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let (Some(oid), Some(kind), Some(size_s)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let size = size_s.parse::<u64>()?;
        objects.insert(oid.to_string(), (kind.to_string(), size));
    }
    Ok(objects)
}

fn blob_objects(objects: &BTreeMap<String, (String, u64)>) -> BTreeMap<String, u64> {
    objects
        .iter()
        .filter(|(_, (kind, _))| kind == "blob")
        .map(|(oid, (_, size))| (oid.clone(), *size))
        .collect()
}

fn tree_objects(objects: &BTreeMap<String, (String, u64)>) -> BTreeSet<String> {
    objects
        .iter()
        .filter(|(_, (kind, _))| kind == "tree")
        .map(|(oid, _)| oid.clone())
        .collect()
}

fn ls_tree_paths(repo: &Path, git_ref: &str) -> Result<BTreeSet<String>, Box<dyn Error>> {
    let raw = git_ok(repo, &["ls-tree", "-r", "--name-only", git_ref])?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect())
}

fn write_sparse_file(path: &Path, total_len: u64, prefix: &[u8]) -> Result<(), Box<dyn Error>> {
    let mut file = fs::File::create(path)?;
    file.write_all(prefix)?;
    file.set_len(total_len)?;
    file.flush()?;
    Ok(())
}

fn read_file_prefix(path: &Path, len: usize) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut file = fs::File::open(path)?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn set_index_times(path: &Path, time: SystemTime) -> Result<(), Box<dyn Error>> {
    fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_times(fs::FileTimes::new().set_modified(time).set_accessed(time))?;
    Ok(())
}

#[tokio::test]
async fn reused_index_respects_new_ignore_rules_and_force_added_files() -> TestResult {
    let tmp = TempDir::new("ignore-changes")?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    let engine = VcsEngine::new();
    fs::write(repo.join("old.log"), "one")?;
    let first = engine.capture_checkpoint(&repo, "ignored", 1).await?;
    assert!(ls_tree_paths(&repo, &first.checkpoint_ref)?.contains("old.log"));

    fs::write(repo.join(".gitignore"), "*.log\n")?;
    fs::write(repo.join("wanted.log"), "two")?;
    git_ok(&repo, &["add", "-f", "--", "wanted.log"])?;
    let before = fs::read(repo.join(".git/index"))?;
    let second = engine.capture_checkpoint(&repo, "ignored", 2).await?;
    let files = ls_tree_paths(&repo, &second.checkpoint_ref)?;
    assert!(files.contains("wanted.log"));
    assert!(!files.contains("old.log"));
    assert_eq!(fs::read(repo.join(".git/index"))?, before);
    Ok(())
}

#[tokio::test]
async fn clean_head_skips_scratch_index_and_reuses_tree_with_zero_extra_blobs() -> TestResult {
    let tmp = TempDir::new("clean-head")?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    fs::create_dir_all(repo.join("src"))?;
    fs::write(repo.join("src/lib.rs"), "pub fn ok() {}\n")?;
    git_ok(&repo, &["add", "src/lib.rs"])?;
    git_ok(&repo, &["commit", "-m", "add src"])?;

    let layout = VcsEngine::resolve_git_dir_layout(&repo)?;
    let head_oid = git_ok(&repo, &["rev-parse", "HEAD"])?;
    let head_tree = git_ok(&repo, &["rev-parse", "HEAD^{tree}"])?;
    let index_before = fs::read(layout.git_dir.join("index"))?;
    let objs_before = list_git_objects(&repo)?;
    let blobs_before = blob_objects(&objs_before);
    let trees_before = tree_objects(&objs_before);

    let engine = VcsEngine::new();
    for ordinal in [1u64, 2u64] {
        let cp = engine
            .capture_checkpoint(&repo, "clean-head-scope", ordinal)
            .await?;
        assert_eq!(
            cp.checkpoint_ref,
            checkpoint_ref_for_scope("clean-head-scope", ordinal)
        );
        assert_eq!(cp.head_oid.as_deref(), Some(head_oid.as_str()));
        assert_eq!(cp.tree_oid, head_tree);
        assert_eq!(
            git_ok(
                &repo,
                &["rev-parse", &format!("{}^{{tree}}", cp.checkpoint_ref)]
            )?,
            head_tree
        );
    }

    assert!(!layout.common_dir.join("coop-checkpoint-indexes").exists());
    assert_eq!(fs::read(layout.git_dir.join("index"))?, index_before);
    let objs_after = list_git_objects(&repo)?;
    assert_eq!(blob_objects(&objs_after), blobs_before);
    assert_eq!(tree_objects(&objs_after), trees_before);
    Ok(())
}

#[tokio::test]
async fn reuses_scope_scratch_index_in_common_dir_and_preserves_staged_real_index_bytes()
-> TestResult {
    let tmp = TempDir::new("reuse-index")?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;

    fs::write(repo.join("staged.txt"), "staged-content\n")?;
    git_ok(&repo, &["add", "staged.txt"])?;
    let layout = VcsEngine::resolve_git_dir_layout(&repo)?;
    let real_index = layout.git_dir.join("index");
    let index_before = fs::read(&real_index)?;

    let engine = VcsEngine::new();
    let scope = "reuse-scope-main";
    let expected_index = scope_index_path(&layout.common_dir, scope);
    let expected_name = scope_index_name(scope);

    fs::write(repo.join("README.md"), "turn-1\n")?;
    fs::write(repo.join("untracked_a.txt"), "a\n")?;
    let cp1 = engine.capture_checkpoint(&repo, scope, 1).await?;

    assert!(expected_index.is_file());
    assert!(fs::metadata(&expected_index)?.len() > 0);
    assert_eq!(
        list_scratch_index_names(&layout.common_dir)?,
        BTreeSet::from([expected_name.clone()])
    );
    assert_eq!(fs::read(&real_index)?, index_before);
    assert_eq!(
        git_ok(&repo, &["diff", "--cached", "--name-only"])?,
        "staged.txt"
    );

    let past = SystemTime::now()
        .checked_sub(Duration::from_secs(120))
        .ok_or("clock before epoch")?;
    set_index_times(&expected_index, past)?;
    let scratch_t1 = fs::read(&expected_index)?;

    fs::write(repo.join("README.md"), "turn-2\n")?;
    fs::write(repo.join("untracked_b.txt"), "b\n")?;
    let cp2 = engine.capture_checkpoint(&repo, scope, 2).await?;

    assert_eq!(
        list_scratch_index_names(&layout.common_dir)?,
        BTreeSet::from([expected_name.clone()])
    );
    assert!(fs::metadata(&expected_index)?.modified()? > past);
    assert_ne!(fs::read(&expected_index)?, scratch_t1);
    let idx_str = expected_index
        .to_str()
        .ok_or("non-utf8 scratch index path")?;
    let indexed_files = git_ok_with_env(
        &repo,
        &["ls-files"],
        &[("GIT_INDEX_FILE", idx_str), ("GIT_OPTIONAL_LOCKS", "0")],
    )?;
    assert!(indexed_files.lines().any(|line| line == "untracked_b.txt"));
    assert_eq!(fs::read(&real_index)?, index_before);
    assert_eq!(
        git_ok(&repo, &["diff", "--cached", "--name-only"])?,
        "staged.txt"
    );

    let diff = engine
        .diff_checkpoints(&repo, &cp1.checkpoint_ref, &cp2.checkpoint_ref)
        .await?;
    let diff_paths: BTreeSet<&str> = diff.files.iter().map(|f| f.path.as_str()).collect();
    assert!(diff_paths.contains("README.md"));
    assert!(diff_paths.contains("untracked_b.txt"));
    assert!(!diff_paths.contains("staged.txt"));

    let wt = tmp.path().join("linked-wt");
    let wt_str = wt.to_str().ok_or("non-utf8 worktree path")?;
    git_ok(&repo, &["worktree", "add", "-b", "wt-branch", wt_str])?;
    let wt_layout = VcsEngine::resolve_git_dir_layout(&wt)?;
    assert!(wt_layout.is_linked_worktree);
    fs::write(wt.join("wt_staged.txt"), "wt-staged\n")?;
    git_ok(&wt, &["add", "wt_staged.txt"])?;
    let wt_index = wt_layout.git_dir.join("index");
    let wt_index_before = fs::read(&wt_index)?;

    let wt_scope = "reuse-scope-wt";
    let wt_scratch = scope_index_path(&layout.common_dir, wt_scope);
    fs::write(wt.join("wt_dirty.txt"), "v1\n")?;
    engine.capture_checkpoint(&wt, wt_scope, 1).await?;
    fs::write(wt.join("wt_dirty.txt"), "v2\n")?;
    engine.capture_checkpoint(&wt, wt_scope, 2).await?;

    assert!(wt_scratch.is_file());
    assert!(!wt_layout.git_dir.join("coop-checkpoint-indexes").exists());
    assert_eq!(
        list_scratch_index_names(&layout.common_dir)?,
        BTreeSet::from([expected_name, scope_index_name(wt_scope)])
    );
    assert_eq!(fs::read(&wt_index)?, wt_index_before);
    assert_eq!(fs::read(&real_index)?, index_before);
    Ok(())
}

#[tokio::test]
async fn scratch_index_lru_evicts_least_recently_used_beyond_32_scopes() -> TestResult {
    let tmp = TempDir::new("lru-32")?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    fs::write(repo.join("dirty.txt"), "dirty\n")?;

    let common_dir = VcsEngine::resolve_git_dir_layout(&repo)?.common_dir;
    let engine = VcsEngine::new();
    let base_time = SystemTime::now()
        .checked_sub(Duration::from_secs(3600))
        .ok_or("clock before epoch")?;

    for idx in 0..32u64 {
        let scope = format!("lru-scope-{idx:02}");
        engine.capture_checkpoint(&repo, &scope, 1).await?;
        let index_path = scope_index_path(&common_dir, &scope);
        assert!(index_path.is_file());
        set_index_times(&index_path, base_time + Duration::from_secs(idx * 10))?;
    }
    assert_eq!(list_scratch_index_names(&common_dir)?.len(), 32);

    // Refresh the oldest scope so eviction must target lru-scope-01/02 instead of FIFO order.
    engine.capture_checkpoint(&repo, "lru-scope-00", 2).await?;
    assert_eq!(list_scratch_index_names(&common_dir)?.len(), 32);

    engine.capture_checkpoint(&repo, "lru-scope-32", 1).await?;
    engine.capture_checkpoint(&repo, "lru-scope-33", 1).await?;

    assert_eq!(list_scratch_index_names(&common_dir)?.len(), 32);
    assert!(!scope_index_path(&common_dir, "lru-scope-01").exists());
    assert!(!scope_index_path(&common_dir, "lru-scope-02").exists());
    assert!(scope_index_path(&common_dir, "lru-scope-00").exists());
    assert!(scope_index_path(&common_dir, "lru-scope-03").exists());
    assert!(scope_index_path(&common_dir, "lru-scope-32").exists());
    assert!(scope_index_path(&common_dir, "lru-scope-33").exists());

    // Evicted scope transparently re-creates its scratch index and evicts the next LRU entry.
    engine.capture_checkpoint(&repo, "lru-scope-01", 2).await?;
    assert_eq!(list_scratch_index_names(&common_dir)?.len(), 32);
    assert!(scope_index_path(&common_dir, "lru-scope-01").exists());
    assert!(!scope_index_path(&common_dir, "lru-scope-03").exists());
    assert!(scope_index_path(&common_dir, "lru-scope-00").exists());
    Ok(())
}

#[tokio::test]
async fn oversized_sparse_untracked_excluded_without_blob_and_preserved_on_restore() -> TestResult {
    assert_eq!(CHECKPOINT_MAX_UNTRACKED_FILE_BYTES, 50 * 1024 * 1024);

    let tmp = TempDir::new("blob-cap-restore")?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;

    let engine = VcsEngine::new();
    let scope = "blob-cap-scope";
    let cp0 = engine.capture_checkpoint(&repo, scope, 0).await?;
    let blobs_initial = blob_objects(&list_git_objects(&repo)?);

    let oversized_len = CHECKPOINT_MAX_UNTRACKED_FILE_BYTES + 1;
    let huge_prefix = b"HUGE-SPARSE-V1\n";
    fs::write(repo.join("small.txt"), "small-v1\n")?;
    write_sparse_file(&repo.join("huge.bin"), oversized_len, huge_prefix)?;

    let cp1 = engine.capture_checkpoint(&repo, scope, 1).await?;
    let cp1_paths = ls_tree_paths(&repo, &cp1.checkpoint_ref)?;
    assert!(cp1_paths.contains("README.md"));
    assert!(cp1_paths.contains("small.txt"));
    assert!(!cp1_paths.contains("huge.bin"));

    let blobs_after_cp1 = blob_objects(&list_git_objects(&repo)?);
    let new_blobs_cp1: BTreeMap<String, u64> = blobs_after_cp1
        .iter()
        .filter(|(oid, _)| !blobs_initial.contains_key(oid.as_str()))
        .map(|(oid, &sz)| (oid.clone(), sz))
        .collect();
    let small_v1_oid = git_ok(
        &repo,
        &["rev-parse", &format!("{}:small.txt", cp1.checkpoint_ref)],
    )?;
    assert_eq!(new_blobs_cp1.len(), 1);
    assert_eq!(
        new_blobs_cp1.get(&small_v1_oid),
        Some(&(b"small-v1\n".len() as u64))
    );
    assert!(
        blobs_after_cp1
            .values()
            .all(|&sz| sz <= CHECKPOINT_MAX_UNTRACKED_FILE_BYTES)
    );

    fs::write(repo.join("README.md"), "modified-after-cp1\n")?;
    fs::write(repo.join("small.txt"), "small-v2\n")?;
    fs::write(repo.join("extra.txt"), "extra-after-cp1\n")?;
    let cp2 = engine.capture_checkpoint(&repo, scope, 2).await?;
    let cp2_paths = ls_tree_paths(&repo, &cp2.checkpoint_ref)?;
    assert!(cp2_paths.contains("small.txt"));
    assert!(cp2_paths.contains("extra.txt"));
    assert!(!cp2_paths.contains("huge.bin"));
    assert!(
        blob_objects(&list_git_objects(&repo)?)
            .values()
            .all(|&sz| sz <= CHECKPOINT_MAX_UNTRACKED_FILE_BYTES)
    );

    engine
        .restore_checkpoint(&repo, &cp1.checkpoint_ref)
        .await?;
    assert_eq!(
        fs::read_to_string(repo.join("README.md"))?,
        "base-content\n"
    );
    assert_eq!(fs::read_to_string(repo.join("small.txt"))?, "small-v1\n");
    assert!(!repo.join("extra.txt").exists());
    assert_eq!(fs::metadata(repo.join("huge.bin"))?.len(), oversized_len);
    assert_eq!(
        read_file_prefix(&repo.join("huge.bin"), huge_prefix.len())?,
        huge_prefix
    );

    engine
        .restore_checkpoint(&repo, &cp0.checkpoint_ref)
        .await?;
    assert!(!repo.join("small.txt").exists());
    assert_eq!(fs::metadata(repo.join("huge.bin"))?.len(), oversized_len);
    assert_eq!(
        read_file_prefix(&repo.join("huge.bin"), huge_prefix.len())?,
        huge_prefix
    );
    Ok(())
}

#[tokio::test]
async fn restore_does_not_replace_an_oversized_parent_with_a_directory() -> TestResult {
    let tmp = TempDir::new("parent-collision")?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;
    let dir = repo.join("artifact");
    fs::create_dir(&dir)?;
    fs::write(dir.join("part.txt"), "original")?;
    let engine = VcsEngine::new();
    let checkpoint = engine.capture_checkpoint(&repo, "parent", 1).await?;
    fs::remove_file(dir.join("part.txt"))?;
    fs::remove_dir(&dir)?;
    let size = CHECKPOINT_MAX_UNTRACKED_FILE_BYTES + 1;
    write_sparse_file(&dir, size, b"keep")?;
    assert!(matches!(
        engine.restore_checkpoint(&repo, &checkpoint.checkpoint_ref).await,
        Err(VcsError::InvalidPath { .. })
    ));
    assert_eq!(fs::metadata(&dir)?.len(), size);
    assert_eq!(read_file_prefix(&dir, 4)?, b"keep");
    Ok(())
}

#[tokio::test]
async fn previously_small_untracked_file_growing_past_cap_is_excluded_without_writing_blob()
-> TestResult {
    let tmp = TempDir::new("growing-cap")?;
    let repo = tmp.path().join("repo");
    init_repo(&repo)?;

    let engine = VcsEngine::new();
    let scope = "growing-untracked-scope";
    let oversized_len = CHECKPOINT_MAX_UNTRACKED_FILE_BYTES + 1;
    let grew_prefix = b"GREW-PAST-CAP\n";

    fs::write(repo.join("growing.bin"), b"tiny-v1\n")?;
    fs::write(repo.join("normal.txt"), "normal-v1\n")?;
    let cp1 = engine.capture_checkpoint(&repo, scope, 1).await?;
    let cp1_paths = ls_tree_paths(&repo, &cp1.checkpoint_ref)?;
    assert!(cp1_paths.contains("growing.bin"));
    assert!(cp1_paths.contains("normal.txt"));
    let blobs_after_cp1 = blob_objects(&list_git_objects(&repo)?);

    // Grow the previously captured untracked file past 50 MiB on the same scope.
    write_sparse_file(&repo.join("growing.bin"), oversized_len, grew_prefix)?;
    let cp2 = engine.capture_checkpoint(&repo, scope, 2).await?;
    let cp2_paths = ls_tree_paths(&repo, &cp2.checkpoint_ref)?;
    assert!(!cp2_paths.contains("growing.bin"));
    assert!(cp2_paths.contains("normal.txt"));
    assert!(cp2_paths.contains("README.md"));
    assert_eq!(blob_objects(&list_git_objects(&repo)?), blobs_after_cp1);

    // Restoring cp1 must refuse to clobber the now-oversized untracked file.
    let res = engine.restore_checkpoint(&repo, &cp1.checkpoint_ref).await;
    assert!(matches!(res, Err(VcsError::InvalidPath { .. })));
    assert_eq!(fs::metadata(repo.join("growing.bin"))?.len(), oversized_len);
    assert_eq!(
        read_file_prefix(&repo.join("growing.bin"), grew_prefix.len())?,
        grew_prefix
    );

    // Restoring cp2 rolls back normal untracked changes while preserving the oversized file.
    fs::write(repo.join("normal.txt"), "normal-v2\n")?;
    fs::write(repo.join("transient.txt"), "temp\n")?;
    engine
        .restore_checkpoint(&repo, &cp2.checkpoint_ref)
        .await?;
    assert_eq!(fs::read_to_string(repo.join("normal.txt"))?, "normal-v1\n");
    assert!(!repo.join("transient.txt").exists());
    assert_eq!(fs::metadata(repo.join("growing.bin"))?.len(), oversized_len);
    assert_eq!(
        read_file_prefix(&repo.join("growing.bin"), grew_prefix.len())?,
        grew_prefix
    );
    Ok(())
}
