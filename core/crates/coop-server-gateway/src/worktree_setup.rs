//! Publish worktree preparation snapshots and supervise guarded setup processes.
//! Cancellation drains all registered scripts before acknowledging the command.
use super::*;
use crate::ws_rpc_shell_store::ShellStore;
use coop_process_guard::{GuardedChild, SpawnSpec};
use futures_util::future::{BoxFuture, FutureExt, Shared, join_all};
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use std::{collections::HashMap, sync::Weak};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
struct Progress {
    tail: std::collections::VecDeque<String>,
    fetched: bool,
    submodules: bool,
    setup: bool,
    setup_script: Option<String>,
    path: Option<String>,
}

static PROGRESS: LazyLock<parking_lot::Mutex<std::collections::VecDeque<(String, Progress)>>> =
    LazyLock::new(Default::default);
static OUTPUT: LazyLock<broadcast::Sender<String>> = LazyLock::new(|| broadcast::channel(64).0);

pub(crate) fn checked_out(id: &str, path: &str, fetched: bool, submodules: bool, setup: bool) {
    let mut runs = PROGRESS.lock();
    if runs.len() >= 128 {
        runs.pop_front();
    }
    runs.push_back((
        id.to_owned(),
        Progress {
            fetched,
            submodules,
            setup,
            path: Some(path.into()),
            ..Default::default()
        },
    ));
    let _ = OUTPUT.send(id.to_owned());
}

pub(crate) fn line(id: &str, text: &str) {
    let mut runs = PROGRESS.lock();
    if let Some((_, progress)) = runs.iter_mut().rev().find(|(key, _)| key == id) {
        if progress.tail.len() == 4 {
            progress.tail.pop_front();
        }
        progress.tail.push_back(String::from_utf16_lossy(
            &text.encode_utf16().take(400).collect::<Vec<_>>(),
        ));
        let _ = OUTPUT.send(id.to_owned());
    }
}

const CANCELLED: &str = "Workspace setup cancelled.";
const DRAIN_FAILED: &str = "Could not drain worktree setup processes";
type ScriptTask = Shared<BoxFuture<'static, Result<(), &'static str>>>;

#[derive(Default)]
struct Scripts {
    run: Option<String>,
    tasks: Vec<ScriptTask>,
}

type Gates = HashMap<(usize, String), Weak<Mutex<Scripts>>>;
static GATES: LazyLock<Mutex<Gates>> = LazyLock::new(Default::default);

// Serialize registration, process creation, release and cancellation for just this thread.
fn gate(shell: &Arc<ShellStore>, tid: &str) -> Arc<Mutex<Scripts>> {
    let key = (Arc::as_ptr(shell) as usize, tid.to_owned());
    let mut gates = GATES.lock();
    if let Some(existing) = gates.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    gates.retain(|_, weak| weak.strong_count() != 0);
    let scripts = Arc::new(Mutex::new(Scripts::default()));
    gates.insert(key, Arc::downgrade(&scripts));
    scripts
}

pub(crate) struct SetupRun {
    shell: Arc<ShellStore>,
    tid: String,
    id: String,
    scripts: Arc<Mutex<Scripts>>,
    pub(crate) cancel: CancellationToken,
}

impl SetupRun {
    pub(crate) fn begin(shell: &Arc<ShellStore>, tid: &str, id: &str) -> RpcResult<Option<Self>> {
        let scripts = gate(shell, tid);
        let mut state = scripts.lock();
        // The run becomes visible to cancel before launch registers its token.
        if snapshot(shell.sqlite(), tid)?.1.as_deref() != Some(id) {
            return Ok(None);
        }
        let cancel = shell.register_worktree_cancel(tid);
        state.run = Some(id.into());
        state.tasks.clear();
        drop(state);
        Ok(Some(Self {
            shell: shell.clone(),
            tid: tid.into(),
            id: id.into(),
            scripts,
            cancel,
        }))
    }

    pub(crate) fn while_active<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        let _guard = self.scripts.lock();
        (!self.cancel.is_cancelled()).then(f)
    }
}

impl Drop for SetupRun {
    fn drop(&mut self) {
        let _ = self.while_active(|| self.shell.clear_worktree_cancel(&self.tid));
    }
}

pub(crate) fn start_script(
    spec: SpawnSpec,
    run: Option<&SetupRun>,
    name: &str,
) -> Result<ScriptTask, &'static str> {
    let mut state = run.map(|r| r.scripts.lock());
    let cancel = run.map(|r| r.cancel.clone()).unwrap_or_default();
    if cancel.is_cancelled() {
        return Err(CANCELLED);
    }
    let child = GuardedChild::spawn(spec).map_err(|_| "Cannot start worktree setup script")?;
    let task = supervise(child, cancel, run.map(|r| r.id.clone()))
        .boxed()
        .shared();
    if let (Some(state), Some(run)) = (&mut state, run) {
        state.tasks.push(task.clone());
        let mut runs = PROGRESS.lock();
        if let Some((_, p)) = runs.iter_mut().rev().find(|(key, _)| key == &run.id) {
            let label: String = name.chars().filter(|c| !c.is_control()).take(100).collect();
            p.setup_script = Some(if label.trim().is_empty() {
                format!("Setup script {}", state.tasks.len())
            } else {
                label.trim().to_owned()
            });
            let _ = OUTPUT.send(run.id.clone());
        }
    }
    Ok(task)
}

async fn drain_setup(mut pipe: impl tokio::io::AsyncRead + Unpin, run: Option<&str>) {
    use tokio::io::AsyncReadExt;
    let mut buf = [0; 4096];
    let mut line = Vec::new();
    while let Ok(count) = pipe.read(&mut buf).await {
        if count == 0 {
            break;
        }
        for &byte in &buf[..count] {
            if matches!(byte, b'\r' | b'\n') {
                if !line.is_empty()
                    && let Some(id) = run
                {
                    self::line(id, &String::from_utf8_lossy(&line));
                }
                line.clear();
            } else if line.len() < 2048 {
                line.push(byte);
            }
        }
    }
    if !line.is_empty()
        && let Some(id) = run
    {
        self::line(id, &String::from_utf8_lossy(&line));
    }
}

async fn supervise(
    mut child: GuardedChild,
    cancel: CancellationToken,
    run: Option<String>,
) -> Result<(), &'static str> {
    drop(child.take_stdin());
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(CANCELLED),
        _ = tokio::time::sleep(Duration::from_secs(600)) => Err("Worktree setup timed out"),
        result = async {
            let stdout = child.take_stdout().ok_or("Setup stdout unavailable")?;
            let stderr = child.take_stderr().ok_or("Setup stderr unavailable")?;
            let (status, _, _) = tokio::join!(
                child.wait(),
                drain_setup(stdout, run.as_deref()),
                drain_setup(stderr, run.as_deref()),
            );
            match status {
                Ok(s) if s.success() => Ok(()),
                _ => Err("Worktree setup script failed"),
            }
        } => result,
    };
    // A shell exit can race cancellation and leave other members of its job alive.
    tokio::task::spawn_blocking(move || {
        let drained = child.kill_tree_and_wait(Duration::from_secs(10));
        drop(child);
        drained
    })
    .await
    .map_err(|_| DRAIN_FAILED)?
    .map_err(|_| DRAIN_FAILED)?;
    result
}

fn snapshot(db: &SqliteKernel, tid: &str) -> RpcResult<(Value, Option<String>)> {
    db.read(|conn|{
        let row=conn.query_row("SELECT r.run_id,r.status,r.payload_json,t.payload_json,i.payload_json,
            COALESCE((SELECT MAX(sequence) FROM orchestration_events WHERE stream_id=?1),0)
          FROM orchestration_v2_projection_threads t JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id
          JOIN orchestration_v2_projection_turn_items i ON i.thread_id=r.thread_id AND i.run_id=r.run_id
            AND i.type='command_execution' AND json_extract(i.payload_json,'$.input')='Preparing workspace'
          WHERE t.thread_id=?1 AND t.deleted_at IS NULL
            AND json_extract(r.payload_json,'$.workspacePreparation.type')='worktree'
          ORDER BY r.ordinal DESC LIMIT 1",[tid],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,
            r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,i64>(5)?))).optional()?;
        let Some((id,status,run,thread,item,seq))=row else{return Ok((Value::Null,None));};
        let parse=|s:&str|serde_json::from_str::<Value>(s).map_err(|_|coop_sqlite::SqliteError::WriteRejected{reason:"malformed setup record".into()});
        let (run,thread,item)=(parse(&run)?,parse(&thread)?,parse(&item)?);
        let prep=&run["workspacePreparation"];
        let phase=match item["status"].as_str(){
            Some("failed") if item["output"]==CANCELLED=>"cancelled",
            Some("failed")=>"failed",Some("cancelled")=>"cancelled",
            Some("completed")=>"done",_ if status=="preparing"=>"running",_=>"failed"
        };
        let progress = PROGRESS.lock().iter().rev().find(|(key,_)| key == &id)
            .map(|(_,p)| p.clone()).unwrap_or_default();
        let setup=progress.setup || item["title"]=="Starting setup script";
        let checked = progress.path.is_some() || setup || phase == "done";
        let nonempty = |s: &Value| s.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let mut stages=Vec::new();
        for stage in ["fetch","checkout","submodules","setup-script","agent"]{
            let active=(stage=="checkout" && !checked)||(stage=="setup-script" && setup);
            let state=if active {
                match phase {"running"=>"running","done"=>"done",_=>"failed"}
            }else if stage=="checkout" && checked || stage=="agent" && phase=="done"
                || stage=="fetch" && progress.fetched || stage=="submodules" && progress.submodules {"done"}
            else if checked && matches!(stage,"fetch"|"submodules"|"setup-script") {"skipped"}
            else if phase=="running" && stage!="fetch" {"pending"} else {"skipped"};
            stages.push(json!({"id":stage,"status":state,"startedAt":if active{&item["startedAt"]}else{&Value::Null},
                "endedAt":if active{&item["completedAt"]}else{&Value::Null},"percent":null,
                "detail":if active{item["title"].as_str().map(|s| clipped(s, 200))}else{None},"tail":if stage=="setup-script"{json!(progress.tail)}else{json!([])}}));
        }
        let error=if phase=="failed"{item["output"].as_str().map(|s| clipped(s, 500))}else{None};
        Ok((json!({"threadId":tid,"phase":phase,"startedAt":item["startedAt"],"endedAt":item["completedAt"],
            "branch":nonempty(&prep["branch"]).or_else(||nonempty(&thread["branch"])),"baseRef":nonempty(&prep["baseRef"]),"worktreePath":progress.path.as_deref().map(str::trim).filter(|s|!s.is_empty()).map(str::to_owned).or_else(||nonempty(&thread["worktreePath"])),
            "setupScript":progress.setup_script,"stages":stages,"error":error,"sequence":seq}),(phase=="running").then_some(id)))
    }).map_err(|_|unavailable())
}

fn clipped(text: &str, mut units: usize) -> String {
    text.chars()
        .take_while(|c| {
            let Some(rest) = units.checked_sub(c.len_utf16()) else {
                return false;
            };
            units = rest;
            true
        })
        .collect()
}

pub(super) fn dispatch(
    method: &str,
    payload: &Value,
    shell: &Arc<ShellStore>,
) -> RpcResult<WsRpcOutcome> {
    let tid = required(payload, "threadId")?.to_owned();
    let db = Arc::clone(shell.sqlite());
    if method == "worktreeSetup.cancel" {
        let scripts = gate(shell, &tid);
        let state = scripts.lock();
        let (_, active) = snapshot(&db, &tid)?;
        let Some(id) = active else {
            return Ok(WsRpcOutcome::Unary(json!({"cancelled":false})));
        };
        let mut message = CANCELLED;
        if state.run.as_deref().is_none_or(|run| run == id) {
            shell.cancel_worktree_setup(&tid);
            // Drive the same futures even if this RPC occupies the sole Tokio worker.
            if !state.tasks.is_empty()
                && !crate::workspace_roots::block_on_runtime(join_all(state.tasks.clone()))
                    .is_ok_and(|results| !results.contains(&Err(DRAIN_FAILED)))
            {
                message = DRAIN_FAILED;
            }
        }
        let result = shell.dispatch_command(&json!({
            "type":"prepared-run.fail",
            "commandId":format!("cancel-setup:{}",crate::auth::random_hex(16)),
            "threadId":tid,"runId":id,
            "failure":{"class":"unknown","message":message,"retryable":true,"code":null}
        }));
        if message == DRAIN_FAILED {
            return Err(GatewayError::ServiceUnavailable {
                reason: DRAIN_FAILED.into(),
            });
        }
        return match result {
            Ok(_) => Ok(WsRpcOutcome::Unary(json!({"cancelled":true}))),
            Err(GatewayError::BadRequest { .. }) if snapshot(&db, &tid)?.1.is_none() => {
                Ok(WsRpcOutcome::Unary(json!({"cancelled":false})))
            }
            Err(err) => Err(err),
        };
    }
    let mut events = shell.subscribe_thread(&tid);
    let mut output = OUTPUT.subscribe();
    let (initial, mut active) = snapshot(&db, &tid)?;
    let mut last = initial.clone();
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=tx.closed()=>break,
                line=output.recv()=> {
                    if let Ok(id) = line && active.as_ref() != Some(&id) { continue; }
                }
                event=events.recv()=>match event {
                    Err(broadcast::error::RecvError::Closed)=>break,
                    Ok(ev) if !matches!(ev.event.event_type.as_str(),"thread.deleted"|"thread.metadata-updated"|"run.updated"|"run.created")
                        && !(ev.event.event_type=="turn-item.updated" && ev.event.payload["input"]=="Preparing workspace")=>continue,
                    _=>{}
                }
            }
            let Ok((next, run)) = snapshot(&db, &tid) else {
                break;
            };
            active = run;
            if let Some(obj) = last.as_object_mut() {
                obj.insert("sequence".into(), next["sequence"].clone());
            }
            if next != last {
                if tx.send(next.clone()).await.is_err() {
                    break;
                }
                last = next;
            }
        }
    });
    Ok(WsRpcOutcome::LiveStream {
        initial_chunks: vec![initial],
        rx,
        is_terminal: false,
    })
}

#[cfg(test)]
#[path = "worktree_setup_tests.rs"]
mod tests;
