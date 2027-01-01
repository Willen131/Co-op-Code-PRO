use super::*;

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn pruning_expires_only_inactive_scopes_and_orphaned_git_locks()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "coop-index-retention-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&root)?;
    let sandbox = Sandbox(root);
    let lease = acquire_scratch_index(&sandbox.0, &sandbox.0, "active").await?;
    let dir = &lease.scratch_dir;
    let inactive = dir.join(format!("{}.index", scope_index_key("inactive")));
    let orphan = inactive.with_extension("index.lock");
    let active_lock = lease.index_path().with_extension("index.lock");
    for path in [&inactive, &orphan, &active_lock, &lease.index_path] {
        fs::write(path, b"test")?;
    }
    let before = fs::metadata(lease.index_path())?.modified()?;
    record_index_use(lease.index_path())?;
    assert_eq!(fs::metadata(lease.index_path())?.modified()?, before);
    let later = SystemTime::now() + SCRATCH_INDEX_TTL + Duration::from_secs(10);
    prune_scratch_indexes_at(dir, later, 32, SCRATCH_INDEX_TTL, ORPHAN_LOCK_TTL)?;
    assert!(!inactive.exists() && !orphan.exists());
    assert!(lease.index_path().exists() && active_lock.exists());
    assert!(try_lock_file(&lease.lock_path).is_err());
    Ok(())
}
