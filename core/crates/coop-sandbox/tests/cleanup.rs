use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use coop_sandbox::cleanup::{
    DAY_MS, ORPHAN_WORKTREE_GRACE_MS, PARTIAL_UPLOAD_MAX_AGE_MS, PENDING_ATTACHMENT_MAX_AGE_MS,
    RemovalRetryPolicy, SETTLE_SCRIPT_GRACE_MS, StorageCleaner, TombstonedCheckpointTarget,
    WorktreeCandidate, WorktreeCleanupRules, WorktreeDecision, is_retryable_removal_error,
    is_rotated_log_filename, is_valid_checkpoint_ordinal,
};
use coop_vcs::checkpoint_ref_for_scope;

fn unique_temp_dir(label: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "coop-sandbox-clean-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn base_candidate(now_ms: u64) -> WorktreeCandidate {
    WorktreeCandidate {
        path: PathBuf::from("/tmp/wt"),
        thread_id: String::from("t1"),
        deleted: false,
        archived: false,
        branch: Some(String::from("feat/test")),
        is_scratch: false,
        activity_at_ms: now_ms.saturating_sub(2 * DAY_MS),
        settled_at_ms: None,
        updated_at_ms: now_ms.saturating_sub(2 * DAY_MS),
        is_idle: true,
        has_open_terminal: false,
        protected_by_relay_chain: false,
        shared_without_owner: false,
        is_merged: false,
        is_unchanged: false,
    }
}

#[test]
fn five_worktree_retention_rules_and_grace_periods() {
    let cleaner = StorageCleaner::new();
    let now = 100 * DAY_MS;

    // 1. on_delete
    let mut c = base_candidate(now);
    c.deleted = true;
    let rules = WorktreeCleanupRules {
        on_delete: true,
        ..Default::default()
    };
    assert!(matches!(
        cleaner.evaluate_worktree(&c, &rules, now),
        WorktreeDecision::Remove { .. }
    ));

    // 2. after_days
    let mut c = base_candidate(now);
    c.activity_at_ms = now - 8 * DAY_MS;
    let rules = WorktreeCleanupRules {
        after_days: Some(7),
        ..Default::default()
    };
    assert!(matches!(
        cleaner.evaluate_worktree(&c, &rules, now),
        WorktreeDecision::Remove { .. }
    ));

    // 3. settled_after_days + 60s settle grace
    let mut c = base_candidate(now);
    c.settled_at_ms = Some(now - 30_000);
    c.updated_at_ms = now - 30_000;
    let rules = WorktreeCleanupRules {
        settled_after_days: Some(0),
        ..Default::default()
    };
    assert_eq!(
        cleaner.evaluate_worktree(&c, &rules, now),
        WorktreeDecision::Keep {
            reason: String::from("Settled moments ago"),
            wait_for_stop: true,
        }
    );
    c.settled_at_ms = Some(now - SETTLE_SCRIPT_GRACE_MS - 1);
    c.updated_at_ms = now - SETTLE_SCRIPT_GRACE_MS - 1;
    assert!(matches!(
        cleaner.evaluate_worktree(&c, &rules, now),
        WorktreeDecision::Remove { .. }
    ));

    // 4. on_merge
    let mut c = base_candidate(now);
    c.is_merged = true;
    let rules = WorktreeCleanupRules {
        on_merge: true,
        ..Default::default()
    };
    assert!(matches!(
        cleaner.evaluate_worktree(&c, &rules, now),
        WorktreeDecision::Remove { .. }
    ));

    // 5. unchanged (requires settled or archived)
    let mut c = base_candidate(now);
    c.is_unchanged = true;
    c.archived = true;
    let rules = WorktreeCleanupRules {
        unchanged: true,
        ..Default::default()
    };
    assert!(matches!(
        cleaner.evaluate_worktree(&c, &rules, now),
        WorktreeDecision::Remove { .. }
    ));

    // 1h orphan grace
    assert!(!cleaner.is_orphan_eligible(now - ORPHAN_WORKTREE_GRACE_MS + 1, now));
    assert!(cleaner.is_orphan_eligible(now - ORPHAN_WORKTREE_GRACE_MS, now));
}

#[tokio::test]
async fn remove_directory_strips_readonly_and_sweeps_logs_artifacts_attachments()
-> Result<(), Box<dyn std::error::Error>> {
    let root = unique_temp_dir("files")?;
    let cleaner = StorageCleaner::with_retry_policy(RemovalRetryPolicy {
        max_retries: 4,
        initial_backoff: Duration::from_millis(5),
        max_backoff: Duration::from_millis(20),
    });

    // Retryable error classification
    assert!(is_retryable_removal_error(&std::io::Error::from(
        std::io::ErrorKind::PermissionDenied
    )));
    assert!(is_retryable_removal_error(&std::io::Error::from(
        std::io::ErrorKind::DirectoryNotEmpty
    )));

    // Read-only file inside directory removed via retry + attribute strip
    let ro_dir = root.join("ro-worktree");
    fs::create_dir_all(&ro_dir)?;
    let ro_file = ro_dir.join("pack.idx");
    fs::write(&ro_file, b"packdata")?;
    let mut perms = fs::metadata(&ro_file)?.permissions();
    perms.set_readonly(true);
    fs::set_permissions(&ro_file, perms)?;
    cleaner.remove_directory(&ro_dir).await?;
    assert!(!ro_dir.exists());

    // Rotated logs & browser artifacts TTL
    assert!(is_rotated_log_filename("server.log.1"));
    assert!(is_rotated_log_filename("events.ndjson.42"));
    assert!(!is_rotated_log_filename("server.log"));
    assert!(!is_rotated_log_filename("server.log.bak"));

    let logs_dir = root.join("logs");
    let sub_logs = logs_dir.join("nested");
    fs::create_dir_all(&sub_logs)?;
    fs::write(logs_dir.join("server.log"), b"active")?;
    fs::write(sub_logs.join("server.log.1"), b"old-rotated")?;
    fs::write(sub_logs.join("trace.ndjson.2"), b"old-ndjson")?;

    let artifacts_dir = root.join("browser-artifacts");
    fs::create_dir_all(&artifacts_dir)?;
    fs::write(artifacts_dir.join("shot.png"), b"png-bytes")?;

    let now_ms = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    let future_now = now_ms + 10 * DAY_MS;

    let log_rep = cleaner.clean_rotated_logs(&logs_dir, 7, future_now)?;
    assert_eq!(log_rep.files_removed, 2);
    assert!(logs_dir.join("server.log").exists());

    let art_rep = cleaner.clean_browser_artifacts(&artifacts_dir, 7, future_now)?;
    assert_eq!(art_rep.files_removed, 1);
    assert!(!artifacts_dir.join("shot.png").exists());

    // Attachment GC: 24h unclaimed pending + 1h unfinished .part, preserving claimed
    let att_dir = root.join("attachments");
    fs::create_dir_all(&att_dir)?;
    let partial = att_dir.join("upload-1.part");
    let pending = att_dir.join("pending-12345678-1234-1234-1234-123456789abc.png");
    let claimed = att_dir.join("thread1-12345678-1234-1234-1234-123456789abc.png");
    fs::write(&partial, b"part")?;
    fs::write(&pending, b"pend")?;
    fs::write(&claimed, b"keep")?;

    let after_2h = cleaner.sweep_stale_attachments(&att_dir, now_ms + PARTIAL_UPLOAD_MAX_AGE_MS + 5_000)?;
    assert_eq!(after_2h.deleted_partial, 1);
    assert_eq!(after_2h.deleted_pending, 0);
    assert!(!partial.exists());
    assert!(pending.exists());

    let after_25h = cleaner.sweep_stale_attachments(&att_dir, now_ms + PENDING_ATTACHMENT_MAX_AGE_MS + 5_000)?;
    assert_eq!(after_25h.deleted_pending, 1);
    assert!(!pending.exists());
    assert!(claimed.exists());

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[tokio::test]
async fn clean_tombstoned_checkpoint_refs_uses_no_deref_and_preserves_foreign_refs()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(is_valid_checkpoint_ordinal("0"));
    assert!(is_valid_checkpoint_ordinal("42"));
    assert!(!is_valid_checkpoint_ordinal("01"));
    assert!(!is_valid_checkpoint_ordinal("abc"));

    let repo = unique_temp_dir("git-refs")?;
    let run_git = |args: &[&str]| -> Result<String, Box<dyn std::error::Error>> {
        let out = Command::new("git").arg("-C").arg(&repo).args(args).output()?;
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };

    run_git(&["init", "-b", "main"])?;
    run_git(&["config", "user.email", "test@coop.local"])?;
    run_git(&["config", "user.name", "Coop Test"])?;
    fs::write(repo.join("README.md"), b"init\n")?;
    run_git(&["add", "README.md"])?;
    run_git(&["commit", "-m", "initial"])?;
    let head = run_git(&["rev-parse", "HEAD"])?;

    let v2_ref0 = checkpoint_ref_for_scope("scope-dead", 0);
    let v2_sym_ref1 = checkpoint_ref_for_scope("scope-dead", 1);
    let v2_bad_leading_zero = format!("{}01", v2_ref0.strip_suffix('0').unwrap_or(""));
    let foreign_ref = checkpoint_ref_for_scope("scope-alive", 0);

    run_git(&["update-ref", &v2_ref0, &head])?;
    run_git(&["symbolic-ref", &v2_sym_ref1, "refs/heads/main"])?;
    run_git(&["update-ref", &v2_bad_leading_zero, &head])?;
    run_git(&["update-ref", &foreign_ref, &head])?;

    let cleaner = StorageCleaner::new();
    let report = cleaner
        .clean_tombstoned_checkpoint_refs(&TombstonedCheckpointTarget {
            repo_cwd: repo.clone(),
            thread_id: String::from("thread-dead"),
            scope_ids: vec![String::from("scope-dead")],
        })
        .await?;

    assert!(report.deleted_refs.contains(&v2_ref0));
    assert!(report.deleted_refs.contains(&v2_sym_ref1));
    assert!(!report.deleted_refs.contains(&v2_bad_leading_zero));
    assert!(!report.deleted_refs.contains(&foreign_ref));

    // `--no-deref` guarantees `refs/heads/main` survived deletion of the symbolic checkpoint ref!
    assert_eq!(run_git(&["rev-parse", "refs/heads/main"])?, head);
    assert_eq!(run_git(&["rev-parse", &foreign_ref])?, head);

    let _ = fs::remove_dir_all(&repo);
    Ok(())
}

fn create_dir_link(link: &std::path::Path, target: &std::path::Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let status = Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status()?;
        if !status.success() {
            return Err(std::io::Error::other("mklink /J failed"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::os::unix::fs::symlink(target, link)
    }
}

#[test]
fn canonical_path_key_strips_verbatim_prefix_and_normalizes_case() {
    use coop_sandbox::canonical_path_key;
    use std::path::Path;

    assert!(canonical_path_key(Path::new("")).is_none());
    let a = canonical_path_key(Path::new(r"\\?\Z:\Co-Op\Worktrees\Repo\..\Branch\"));
    let b = canonical_path_key(Path::new(r"z:/co-op/worktrees/branch"));
    assert_eq!(a.as_deref(), Some("z:/co-op/worktrees/branch"));
    assert_eq!(a, b);
}

#[test]
fn managed_worktree_checkout_allows_one_and_two_layers_and_symlinked_root()
-> Result<(), Box<dyn std::error::Error>> {
    use coop_sandbox::is_managed_worktree_checkout;

    let base = unique_temp_dir("managed-wt")?;
    let real_wt_root = base.join("real-worktrees");
    let wt_depth1 = real_wt_root.join("flat-id");
    let wt_depth2 = real_wt_root.join("repo-a").join("feat-1234");
    let wt_depth3 = real_wt_root.join("repo-a").join("nested").join("too-deep");
    let outside = base.join("outside-secret");
    fs::create_dir_all(&wt_depth1)?;
    fs::create_dir_all(&wt_depth2)?;
    fs::create_dir_all(&wt_depth3)?;
    fs::create_dir_all(&outside)?;

    let mounted_root = base.join("mounted-worktrees");
    create_dir_link(&mounted_root, &real_wt_root)?;
    let escaping_link = real_wt_root.join("escape-link");
    create_dir_link(&escaping_link, &outside)?;

    let roots = vec![mounted_root.clone()];
    assert!(is_managed_worktree_checkout(&mounted_root.join("flat-id"), &roots));
    assert!(is_managed_worktree_checkout(&wt_depth1, &roots));
    assert!(is_managed_worktree_checkout(
        &mounted_root.join("repo-a").join("feat-1234"),
        &roots
    ));
    assert!(is_managed_worktree_checkout(&wt_depth2, &roots));
    assert!(!is_managed_worktree_checkout(&mounted_root, &roots));
    assert!(!is_managed_worktree_checkout(&wt_depth3, &roots));
    assert!(!is_managed_worktree_checkout(&escaping_link, &roots));
    assert!(!is_managed_worktree_checkout(
        &mounted_root.join("..").join("outside-secret"),
        &roots
    ));

    let _ = coop_sandbox::unlink_internal_links(&base);
    let _ = fs::remove_dir_all(&base);
    Ok(())
}

#[tokio::test]
async fn unlink_internal_links_protects_external_targets_during_cleanup()
-> Result<(), Box<dyn std::error::Error>> {
    use coop_sandbox::unlink_internal_links;

    let base = unique_temp_dir("unlink-links")?;
    let scratch = base.join("scratch-1");
    let nested = scratch.join("sub");
    let external = base.join("external-keep");
    fs::create_dir_all(&nested)?;
    fs::create_dir_all(&external)?;
    let sentinel = external.join("precious.txt");
    fs::write(&sentinel, b"must-survive")?;

    let internal_junction = nested.join("linked-external");
    create_dir_link(&internal_junction, &external)?;
    assert!(internal_junction.join("precious.txt").exists());

    unlink_internal_links(&scratch)?;
    assert!(fs::symlink_metadata(&internal_junction).is_err());
    assert_eq!(fs::read(&sentinel)?, b"must-survive");

    // Re-create junction and verify remove_directory also preserves external target
    create_dir_link(&internal_junction, &external)?;
    StorageCleaner::new().remove_directory(&scratch).await?;
    assert!(!scratch.exists());
    assert_eq!(fs::read(&sentinel)?, b"must-survive");

    let _ = fs::remove_dir_all(&base);
    Ok(())
}
