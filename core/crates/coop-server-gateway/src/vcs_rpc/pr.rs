use super::*;
use crate::forge_rpc::routes;
use coop_scm::{PullRequestState, RemoteRepositoryRef};
use std::time::Instant;
use tokio::sync::{OnceCell, Semaphore};

type Entry = (String, Instant, Arc<OnceCell<Value>>);
static CACHE: parking_lot::Mutex<std::collections::VecDeque<Entry>> =
    parking_lot::Mutex::new(std::collections::VecDeque::new());
static LIMIT: Semaphore = Semaphore::const_new(3);

pub(super) async fn current(remote: &RemoteRepositoryRef, branch: &str) -> Value {
    let key = format!("{}#{branch}", remote.web_url);
    let cell = {
        let mut cache = CACHE.lock();
        cache.retain(|(_, time, _)| time.elapsed() < Duration::from_secs(45));
        if let Some((_, _, cell)) = cache.iter().find(|(id, _, _)| id == &key) {
            Arc::clone(cell)
        } else {
            let cell = Arc::new(OnceCell::new());
            if cache.len() >= 128 {
                cache.pop_front();
            }
            cache.push_back((key, Instant::now(), Arc::clone(&cell)));
            cell
        }
    };
    cell.get_or_init(||async {
        let Ok(_slot) = LIMIT.try_acquire() else {return Value::Null};
        let Ok(Ok(pulls)) = tokio::time::timeout(Duration::from_secs(5),Box::pin(routes::pulls(remote))).await
            else {return Value::Null};
        let Some(pr) = pulls.iter().filter(|pr| pr.head_branch == branch)
            .min_by_key(|pr| routes::state(pr) != "open") else {return Value::Null};
        json!({"number":pr.number,"title":pr.title,"url":pr.web_url,"state":routes::state(pr),
            "baseRef":pr.base_branch,"headRef":pr.head_branch,"isDraft":pr.state==PullRequestState::Draft})
    }).await.clone()
}

pub(super) async fn create(dir: &Path) -> RpcResult<Value> {
    let url = git::run(dir, &["remote", "get-url", "origin"]).await?;
    let repo = routes::recognize(url.trim()).ok_or_else(|| bad("Unsupported origin"))?;
    let head = refs::branch(dir)
        .await?
        .ok_or_else(|| bad("Detached HEAD"))?;
    let base = refs::default_branch(dir)
        .await?
        .ok_or_else(|| bad("Cannot resolve default branch"))?;
    if base == head {
        return Err(bad("Create a feature branch before opening a pull request"));
    }
    let existing = Box::pin(routes::pulls(&repo))
        .await?
        .into_iter()
        .find(|p| routes::state(p) == "open" && p.head_branch == head && p.base_branch == base);
    let (status, pr) = if let Some(pr) = existing {
        ("opened_existing", pr)
    } else {
        let subject = git::run(dir, &["log", "-1", "--format=%s", "HEAD"]).await?;
        let request = coop_scm::PullRequestCreateRequest {
            head_branch: head.clone(),
            base_branch: base.clone(),
            draft: false,
            title: subject.trim().to_owned(),
            body: String::new(),
        };
        ("created", Box::pin(routes::create(&repo, &request)).await?)
    };
    let key = format!("{}#{head}", repo.web_url);
    CACHE.lock().retain(|(id, _, _)| id != &key);
    Ok(
        json!({"status":status,"url":pr.web_url,"number":pr.number,"baseBranch":base,
        "headBranch":head,"title":pr.title}),
    )
}
