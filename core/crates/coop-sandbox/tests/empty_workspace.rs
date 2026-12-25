use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use coop_sandbox::empty_workspace::{
    EMPTY_WORKSPACES_DIRNAME, EmptySandboxManager, resolve_read_only_empty_workspace_path,
};
use coop_sandbox::SandboxError;

fn unique_temp_dir(label: &str) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "coop-sandbox-empty-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[test]
fn resolve_path_uses_case_safe_and_reserved_safe_segments()
-> Result<(), Box<dyn std::error::Error>> {
    let root = unique_temp_dir("resolve")?;
    let a = resolve_read_only_empty_workspace_path(&root, "ThreadA")?;
    let b = resolve_read_only_empty_workspace_path(&root, "threada")?;
    assert_ne!(
        a.to_string_lossy().to_ascii_lowercase(),
        b.to_string_lossy().to_ascii_lowercase()
    );

    let con = resolve_read_only_empty_workspace_path(&root, "CON")?;
    let con_name = con
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    assert!(con_name.starts_with("thread-"));

    let empty_state = resolve_read_only_empty_workspace_path(Path::new("   "), "t1");
    assert!(matches!(
        empty_state,
        Err(SandboxError::UnsafeWorkspacePath { .. })
    ));

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[tokio::test]
async fn ensure_and_cleanup_manage_real_directory_and_replace_stale_file()
-> Result<(), Box<dyn std::error::Error>> {
    let root = unique_temp_dir("lifecycle")?;
    let mgr = EmptySandboxManager::new(&root);

    let expected = mgr.resolve_path("thread-123")?;
    let base_root = root.join(EMPTY_WORKSPACES_DIRNAME);
    fs::create_dir_all(&base_root)?;
    // Place a stale regular file at the workspace path; ensure must remove without following and mkdir.
    fs::write(&expected, b"stale")?;

    let created = mgr.ensure("thread-123").await?;
    assert_eq!(created, expected);
    assert!(created.is_dir());

    // Concurrent ensure calls on the same thread serialize cleanly under the keyed lease.
    let (r1, r2) = tokio::join!(mgr.ensure("thread-123"), mgr.ensure("thread-123"));
    assert_eq!(r1?, created);
    assert_eq!(r2?, created);

    mgr.cleanup("thread-123").await?;
    assert!(!created.exists());

    let _ = fs::remove_dir_all(&root);
    Ok(())
}

#[tokio::test]
async fn rejects_non_directory_base_root() -> Result<(), Box<dyn std::error::Error>> {
    let root = unique_temp_dir("badbase")?;
    let base_root = root.join(EMPTY_WORKSPACES_DIRNAME);
    fs::write(&base_root, b"not a dir")?;

    let mgr = EmptySandboxManager::new(&root);
    let err = mgr.ensure("thread-x").await;
    assert!(matches!(err, Err(SandboxError::UnsafeWorkspacePath { .. })));

    let _ = fs::remove_dir_all(&root);
    Ok(())
}
