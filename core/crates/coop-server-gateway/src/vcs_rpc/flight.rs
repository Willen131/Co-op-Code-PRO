use super::*;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Weak;
use std::time::SystemTime;
use tokio::sync::OnceCell;

#[derive(Hash, PartialEq, Eq, Clone, Default)]
pub(super) struct Stamp {
    root: Option<SystemTime>,
    head: Option<SystemTime>,
    index: Option<SystemTime>,
    worktrees: Option<SystemTime>,
    oid: Option<String>,
}

pub(super) async fn stamp(dir: &Path) -> Stamp {
    let root = dir.to_owned();
    tokio::task::spawn_blocking(move || {
        let Ok(layout) = coop_vcs::resolve_git_dir_layout(&root) else {
            return Stamp::default();
        };
        let modified = |file: PathBuf| std::fs::metadata(file).ok()?.modified().ok();
        Stamp {
            root: modified(root.clone()),
            head: modified(layout.git_dir.join("HEAD")),
            index: modified(layout.git_dir.join("index")),
            worktrees: modified(layout.common_dir.join("worktrees")),
            oid: coop_vcs::VcsEngine::fast_read_head_and_ref(&root, None)
                .ok()
                .and_then(|head| head.head_oid),
        }
    })
    .await
    .unwrap_or_default()
}

type Tasks<T> = Mutex<HashMap<(PathBuf, Stamp), Weak<OnceCell<T>>>>;

pub(super) async fn share<T: Clone>(
    tasks: &Tasks<T>,
    dir: &Path,
    work: impl Future<Output = RpcResult<T>>,
) -> RpcResult<T> {
    let key = (dir.to_owned(), stamp(dir).await);
    let cell = {
        let mut tasks = tasks.lock();
        tasks.retain(|_, weak| weak.strong_count() > 0);
        if let Some(active) = tasks.get(&key).and_then(Weak::upgrade) {
            active
        } else {
            let active = Arc::new(OnceCell::new());
            tasks.insert(key, Arc::downgrade(&active));
            active
        }
    };
    cell.get_or_try_init(|| work).await.cloned()
}

pub(super) async fn status(dir: &Path) -> RpcResult<coop_vcs::WorkspaceStatus> {
    static TASKS: LazyLock<Tasks<coop_vcs::WorkspaceStatus>> = LazyLock::new(Default::default);
    static ENGINE: LazyLock<coop_vcs::VcsEngine> = LazyLock::new(coop_vcs::VcsEngine::new);
    share(&TASKS, dir, async {
        ENGINE
            .read_porcelain_status(dir)
            .await
            .map_err(|_| unavailable())
    })
    .await
}

pub(super) async fn fetch(dir: &Path) -> RpcResult<()> {
    static TASKS: LazyLock<Tasks<()>> = LazyLock::new(Default::default);
    share(&TASKS, dir, async {
        if !git::run(dir, &["remote"]).await?.trim().is_empty() {
            git::run(dir, &["fetch", "--no-recurse-submodules"]).await?;
            let _ = CHANGES.send(dir.to_owned());
        }
        Ok(())
    })
    .await
}

pub(crate) async fn worktrees(dir: &Path) -> RpcResult<Vec<Vec<String>>> {
    static TASKS: LazyLock<Tasks<Vec<Vec<String>>>> = LazyLock::new(Default::default);
    share(&TASKS, dir, git::read_worktrees(dir)).await
}
