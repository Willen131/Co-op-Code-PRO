use std::error::Error;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use coop_vcs::{COOP_PROJECT_FILE_NAME, VcsEngine, VcsError};

type TestResult = Result<(), Box<dyn Error>>;

const SINGLE_FILE_LIMIT_BYTES: u64 = 2 * 1024 * 1024;
const TOTAL_BUDGET_BYTES: u64 = 32 * 1024 * 1024;
const MAX_WORKTREE_COPY_FILES: usize = 32;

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
            "coop-vcs-dirty-sync-{tag}-{}-{seq}",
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
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args(args).stdin(Stdio::null());
    for key in STRIPPED_GIT_ENV {
        cmd.env_remove(key);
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

fn init_parent_and_child(tmp: &TempDir, name: &str) -> Result<(PathBuf, PathBuf), Box<dyn Error>> {
    let parent = tmp.path().join(format!("{name}-parent"));
    let child = tmp.path().join(format!("{name}-child"));
    fs::create_dir_all(&parent)?;
    git_ok(&parent, &["init", "-b", "main"])?;
    git_ok(&parent, &["config", "user.name", "Test User"])?;
    git_ok(&parent, &["config", "user.email", "test@example.com"])?;
    git_ok(&parent, &["config", "core.autocrlf", "false"])?;
    git_ok(&parent, &["config", "commit.gpgsign", "false"])?;
    fs::write(parent.join("README.md"), "base-readme\n")?;
    fs::write(
        parent.join(".gitignore"),
        ".env.local\n.env.*.local\n.ignored/\n",
    )?;
    git_ok(&parent, &["add", "README.md", ".gitignore"])?;
    git_ok(&parent, &["commit", "-m", "initial commit"])?;
    let child_str = child.to_str().ok_or("non-utf8 child path")?;
    git_ok(
        &parent,
        &["worktree", "add", "-b", &format!("{name}-br"), child_str],
    )?;
    Ok((parent, child))
}

fn write_sized_file(path: &Path, total_len: u64, prefix: &[u8]) -> TestResult {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::File::create(path)?;
    file.write_all(prefix)?;
    file.set_len(total_len)?;
    file.flush()?;
    Ok(())
}

fn read_prefix(path: &Path, len: usize) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut file = fs::File::open(path)?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn write_worktree_copy_config(repo: &Path, entries: &[String]) -> TestResult {
    let joined = entries
        .iter()
        .map(|entry| json_escape(entry))
        .collect::<Vec<_>>()
        .join(",");
    let body = format!("{{\"worktreeCopyFiles\":[{joined}]}}\n");
    fs::write(repo.join(COOP_PROJECT_FILE_NAME), body)?;
    Ok(())
}

fn create_dir_link(target: &Path, link: &Path) -> TestResult {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return Ok(());
        }
        let out = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(
                format!("mklink /J failed: {}", String::from_utf8_lossy(&out.stderr)).into(),
            );
        }
        Ok(())
    }
}

fn remove_dir_link(link: &Path) {
    #[cfg(unix)]
    {
        let _ = fs::remove_file(link);
    }
    #[cfg(windows)]
    {
        let _ = fs::remove_dir(link);
    }
}

fn try_create_file_symlink(target: &Path, link: &Path) -> Result<bool, Box<dyn Error>> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => Ok(true),
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(1314) =>
            {
                Ok(false)
            }
            Err(err) => Err(err.into()),
        }
    }
}

#[tokio::test]
async fn ignores_env_local_and_enforces_32_worktree_copy_files_cap() -> TestResult {
    let tmp = TempDir::new("env-and-cap")?;
    let (parent, child) = init_parent_and_child(&tmp, "cap32")?;
    let engine = VcsEngine::new();

    fs::write(parent.join(".env.local"), "SECRET_TOKEN=parent-only\n")?;
    fs::write(parent.join(".env.dev.local"), "DEV_SECRET=1\n")?;
    fs::write(parent.join("README.md"), "dirty-readme\n")?;

    let initial = engine.sync_dirty_worktree(&parent, &child).await?;
    assert!(initial.synced_files.contains(&"README.md".to_string()));
    assert!(!initial.synced_files.contains(&".env.local".to_string()));
    assert!(!initial.synced_files.contains(&".env.dev.local".to_string()));
    assert!(!initial.baseline_files.contains_key(".env.local"));
    assert!(!child.join(".env.local").exists());
    assert!(!child.join(".env.dev.local").exists());
    assert_eq!(
        fs::read_to_string(child.join("README.md"))?,
        "dirty-readme\n"
    );

    let mut allowed_paths = Vec::with_capacity(MAX_WORKTREE_COPY_FILES);
    for idx in 0..MAX_WORKTREE_COPY_FILES {
        let rel = format!(".ignored/item_{idx:02}.txt");
        let full = parent.join(&rel);
        if let Some(dir) = full.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(&full, format!("payload-{idx:02}\n"))?;
        allowed_paths.push(rel);
    }
    write_worktree_copy_config(&parent, &allowed_paths)?;

    let at_cap = engine.sync_dirty_worktree(&parent, &child).await?;
    for (idx, rel) in allowed_paths.iter().enumerate() {
        assert!(at_cap.synced_files.contains(rel), "missing synced {rel}");
        assert_eq!(
            fs::read_to_string(child.join(rel))?,
            format!("payload-{idx:02}\n")
        );
    }
    assert!(!child.join(".env.local").exists());

    let child_over = tmp.path().join("cap33-child");
    let child_over_str = child_over.to_str().ok_or("non-utf8 child_over path")?;
    git_ok(
        &parent,
        &["worktree", "add", "-b", "cap33-br", child_over_str],
    )?;
    let extra = ".ignored/item_32.txt".to_string();
    fs::write(parent.join(&extra), "payload-32\n")?;
    let mut over_paths = allowed_paths;
    over_paths.push(extra.clone());
    assert_eq!(over_paths.len(), MAX_WORKTREE_COPY_FILES + 1);
    write_worktree_copy_config(&parent, &over_paths)?;

    let err = engine.sync_dirty_worktree(&parent, &child_over).await;
    assert!(matches!(
        err,
        Err(VcsError::InvalidPath { ref path, ref reason })
            if path == COOP_PROJECT_FILE_NAME && reason.contains("32")
    ));
    assert!(!child_over.join(".ignored/item_00.txt").exists());
    assert!(!child_over.join(&extra).exists());
    Ok(())
}

#[tokio::test]
async fn enforces_2mib_single_file_and_32mib_total_budget_with_skipped_large_files() -> TestResult {
    let tmp = TempDir::new("budget")?;
    let engine = VcsEngine::new();

    let (parent_single, child_single) = init_parent_and_child(&tmp, "single")?;
    write_sized_file(
        &parent_single.join("exact_2mib.bin"),
        SINGLE_FILE_LIMIT_BYTES,
        b"EXACT2M",
    )?;
    write_sized_file(
        &parent_single.join("over_2mib.bin"),
        SINGLE_FILE_LIMIT_BYTES + 1,
        b"OVER2M!",
    )?;

    let single_report = engine
        .sync_dirty_worktree(&parent_single, &child_single)
        .await?;
    assert!(
        single_report
            .synced_files
            .contains(&"exact_2mib.bin".to_string())
    );
    assert!(
        single_report
            .skipped_large_files
            .contains(&"over_2mib.bin".to_string())
    );
    assert!(
        !single_report
            .synced_files
            .contains(&"over_2mib.bin".to_string())
    );
    assert_eq!(
        fs::metadata(child_single.join("exact_2mib.bin"))?.len(),
        SINGLE_FILE_LIMIT_BYTES
    );
    assert_eq!(
        read_prefix(&child_single.join("exact_2mib.bin"), 7)?,
        b"EXACT2M"
    );
    assert!(!child_single.join("over_2mib.bin").exists());

    // 16 * (2 MiB - 64) leaves exactly 1024 bytes of the 32 MiB total budget.
    let (parent_total, child_total) = init_parent_and_child(&tmp, "total")?;
    let chunk_size = SINGLE_FILE_LIMIT_BYTES - 64;
    for idx in 0..16u64 {
        let name = format!("budget_{idx:02}.bin");
        write_sized_file(
            &parent_total.join(&name),
            chunk_size,
            format!("B{idx:02}").as_bytes(),
        )?;
    }
    let exceeds_remaining = "budget_16_exceeds_remaining.bin";
    let fits_remaining = "budget_17_fits_remaining.bin";
    let after_zero = "budget_18_after_zero.bin";
    write_sized_file(&parent_total.join(exceeds_remaining), 1025, b"OVER")?;
    write_sized_file(&parent_total.join(fits_remaining), 1024, b"FITS")?;
    write_sized_file(&parent_total.join(after_zero), 1, b"X")?;

    let total_report = engine
        .sync_dirty_worktree(&parent_total, &child_total)
        .await?;
    let mut synced_bytes = 0u64;
    for idx in 0..16u64 {
        let name = format!("budget_{idx:02}.bin");
        assert!(total_report.synced_files.contains(&name), "missing {name}");
        let len = fs::metadata(child_total.join(&name))?.len();
        assert_eq!(len, chunk_size);
        synced_bytes += len;
    }
    assert!(
        total_report
            .synced_files
            .contains(&fits_remaining.to_string())
    );
    let fit_len = fs::metadata(child_total.join(fits_remaining))?.len();
    assert_eq!(fit_len, 1024);
    assert_eq!(read_prefix(&child_total.join(fits_remaining), 4)?, b"FITS");
    synced_bytes += fit_len;
    assert_eq!(synced_bytes, TOTAL_BUDGET_BYTES);

    for skipped in [exceeds_remaining, after_zero] {
        assert!(
            total_report
                .skipped_large_files
                .contains(&skipped.to_string()),
            "expected {skipped} in skipped_large_files"
        );
        assert!(!total_report.synced_files.contains(&skipped.to_string()));
        assert!(!child_total.join(skipped).exists());
    }
    Ok(())
}

#[tokio::test]
async fn rejects_symlinks_junctions_and_hardlinks_across_roots_source_and_dest() -> TestResult {
    let tmp = TempDir::new("symlinks")?;
    let engine = VcsEngine::new();
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside)?;
    let outside_secret = outside.join("secret.txt");
    fs::write(&outside_secret, "top-secret\n")?;

    let (parent, child) = init_parent_and_child(&tmp, "links")?;

    // Reject linked/reparse worktree roots directly.
    let linked_parent = tmp.path().join("linked-parent");
    let linked_child = tmp.path().join("linked-child");
    create_dir_link(&parent, &linked_parent)?;
    create_dir_link(&child, &linked_child)?;
    assert!(matches!(
        engine.sync_dirty_worktree(&linked_parent, &child).await,
        Err(VcsError::InvalidPath { .. })
    ));
    assert!(matches!(
        engine.sync_dirty_worktree(&parent, &linked_child).await,
        Err(VcsError::InvalidPath { .. })
    ));
    remove_dir_link(&linked_parent);
    remove_dir_link(&linked_child);

    // Source directory link inside .ignored opted-in via coop-code.json must be skipped as unsafe.
    fs::create_dir_all(parent.join(".ignored"))?;
    let src_link_dir = parent.join(".ignored").join("escape_dir");
    create_dir_link(&outside, &src_link_dir)?;
    write_worktree_copy_config(&parent, &[".ignored/escape_dir/secret.txt".to_string()])?;

    // Destination directory link in child must block writing outside the worktree.
    let dst_link_dir = child.join("dst_escape");
    create_dir_link(&outside, &dst_link_dir)?;
    fs::create_dir_all(parent.join("dst_escape"))?;
    fs::write(parent.join("dst_escape/overwrite.txt"), "pwned\n")?;

    // Hardlink to an outside file must be rejected as unsafe on all platforms.
    fs::hard_link(&outside_secret, parent.join("hardlinked_secret.txt"))?;

    // Regular sibling file proves safe entries still sync when unsafe ones are skipped.
    fs::write(parent.join("normal_ok.txt"), "safe-content\n")?;

    // File symlink (always on Unix; on Windows when symlink privilege is available).
    let file_symlink_created =
        try_create_file_symlink(&outside_secret, &parent.join("file_symlink.txt"))?;

    let report = engine.sync_dirty_worktree(&parent, &child).await?;
    assert!(report.synced_files.contains(&"normal_ok.txt".to_string()));
    assert_eq!(
        fs::read_to_string(child.join("normal_ok.txt"))?,
        "safe-content\n"
    );

    for unsafe_path in [
        ".ignored/escape_dir/secret.txt",
        "dst_escape/overwrite.txt",
        "hardlinked_secret.txt",
    ] {
        assert!(
            report
                .skipped_unsafe_files
                .contains(&unsafe_path.to_string()),
            "expected {unsafe_path} in skipped_unsafe_files: {:?}",
            report.skipped_unsafe_files
        );
        assert!(!report.synced_files.contains(&unsafe_path.to_string()));
    }
    assert!(!child.join(".ignored/escape_dir/secret.txt").exists());
    assert!(!outside.join("overwrite.txt").exists());
    assert!(!child.join("hardlinked_secret.txt").exists());

    if file_symlink_created {
        assert!(
            report
                .skipped_unsafe_files
                .contains(&"file_symlink.txt".to_string())
        );
        assert!(
            !report
                .synced_files
                .contains(&"file_symlink.txt".to_string())
        );
        assert!(!child.join("file_symlink.txt").exists());

        let (cfg_parent, cfg_child) = init_parent_and_child(&tmp, "cfglink")?;
        let ext_cfg = outside.join("ext_coop_code.json");
        fs::write(&ext_cfg, "{\"worktreeCopyFiles\":[]}\n")?;
        if try_create_file_symlink(&ext_cfg, &cfg_parent.join(COOP_PROJECT_FILE_NAME))? {
            assert!(matches!(
                engine.sync_dirty_worktree(&cfg_parent, &cfg_child).await,
                Err(VcsError::InvalidPath { .. })
            ));
        }
    }

    remove_dir_link(&src_link_dir);
    remove_dir_link(&dst_link_dir);
    Ok(())
}

#[tokio::test]
async fn rejects_path_traversal_absolute_and_git_internal_paths_in_worktree_copy_files()
-> TestResult {
    let tmp = TempDir::new("traversal")?;
    let engine = VcsEngine::new();
    let (parent, child) = init_parent_and_child(&tmp, "trav")?;
    fs::write(tmp.path().join("outside.txt"), "do-not-read\n")?;
    let child_git_before = fs::read(child.join(".git"))?;

    for bad_path in [
        "../outside.txt",
        "nested/../../outside.txt",
        "/etc/passwd",
        "C:/Windows/win.ini",
        "nested\\secret.txt",
        ".git/config",
        ".GIT/HEAD",
        "git~1/config",
    ] {
        write_worktree_copy_config(&parent, &[bad_path.to_string()])?;
        let err = engine.sync_dirty_worktree(&parent, &child).await;
        assert!(
            matches!(
                err,
                Err(VcsError::InvalidPath { ref path, .. }) if path == COOP_PROJECT_FILE_NAME
            ),
            "expected InvalidPath for `{bad_path}`, got {err:?}"
        );
    }
    assert_eq!(fs::read(child.join(".git"))?, child_git_before);
    assert!(!child.join("outside.txt").exists());
    Ok(())
}
