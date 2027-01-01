use super::*;
use parking_lot::Mutex;
use std::{collections::HashMap, sync::Weak};
use tokio::sync::RwLock;

type Registry = Mutex<HashMap<String, Weak<RwLock<()>>>>;

pub(super) async fn repository(dir: &Path) -> RpcResult<Arc<RwLock<()>>> {
    static LOCKS: LazyLock<Registry> = LazyLock::new(Default::default);
    let dir = dir.to_owned();
    let key = tokio::task::spawn_blocking(move || {
        // Init and the first readers of the new repository must agree on the key.
        let common = if dir.join(".git").try_exists().map_err(|_| denied())? {
            coop_vcs::resolve_git_dir_layout(&dir)
                .map_err(|_| denied())?
                .common_dir
        } else {
            dir.join(".git")
        };
        crate::workspace_roots::canonical_key(&common).ok_or_else(denied)
    })
    .await
    .map_err(|_| unavailable())??;
    let mut locks = LOCKS.lock();
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::new(RwLock::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    Ok(lock)
}

// Called under the repository write lock, after any conflicting RPC has finished.
pub(super) async fn ensure_idle(db: &Arc<SqliteKernel>, dir: &Path) -> RpcResult<()> {
    let db = db.clone();
    let dir = dir.to_owned();
    tokio::task::spawn_blocking(move || {
        let roots = db.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT coalesce(nullif(trim(json_extract(t.payload_json, '$.worktreePath')), ''), p.workspace_root)
                 FROM orchestration_v2_projection_runs r
                 JOIN orchestration_v2_projection_threads t ON t.thread_id=r.thread_id
                 JOIN projection_projects p ON p.project_id=t.project_id
                 WHERE r.status IN ('pending','preparing','starting','running','waiting')
                   AND t.deleted_at IS NULL AND p.deleted_at IS NULL"
            )?;
            Ok(stmt.query_map([], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
        }).map_err(|_| forbidden("Could not verify active runs"))?;
        for root in roots {
            let path = crate::workspace_files::expand(&root).unwrap_or_else(|_| PathBuf::from(root));
            if !crate::workspace_roots::path_within(&path, &dir) {
                continue;
            }
            // A nested linked worktree has its own HEAD and index.
            if !crate::workspace_roots::same_path(&path, &dir)
                && let Ok(layout) = coop_vcs::resolve_git_dir_layout(&path)
                && !crate::workspace_roots::same_path(&layout.worktree_root, &dir)
            {
                continue;
            }
            return Err(bad("Cannot change checkout while a run is active"));
        }
        Ok(())
    }).await.map_err(|_| unavailable())?
}
