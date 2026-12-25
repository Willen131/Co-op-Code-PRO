//! Follow the same preparation records used by prepared-run commands, including after reconnect.
use super::*;
use crate::ws_rpc_shell_store::ShellStore;
use rusqlite::OptionalExtension;

const CANCELLED: &str = "Workspace setup cancelled.";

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
        let setup=item["title"]=="Starting setup script";
        let mut stages=Vec::new();
        for stage in ["fetch","checkout","submodules","setup-script","agent"]{
            let active=(stage=="checkout" && !setup)||(stage=="setup-script" && setup);
            let state=if active {
                match phase {"running"=>"running","done"=>"done",_=>"failed"}
            }else if stage=="checkout" && setup || stage=="agent" && phase=="done" {"done"}
            else if phase=="running" && stage!="fetch" {"pending"} else {"skipped"};
            stages.push(json!({"id":stage,"status":state,"startedAt":if active{&item["startedAt"]}else{&Value::Null},
                "endedAt":if active{&item["completedAt"]}else{&Value::Null},"percent":null,
                "detail":if active{item["title"].as_str()}else{None},"tail":[]}));
        }
        let error=if phase=="failed"{item["output"].as_str().map(|s| s.chars().take(500).collect::<String>())}else{None};
        Ok((json!({"threadId":tid,"phase":phase,"startedAt":item["startedAt"],"endedAt":item["completedAt"],
            "branch":prep.get("branch").unwrap_or(&thread["branch"]),"baseRef":prep["baseRef"],"worktreePath":thread["worktreePath"],
            "setupScript":null,"stages":stages,"error":error,"sequence":seq}),(phase=="running").then_some(id)))
    }).map_err(|_|unavailable())
}

pub(super) fn dispatch(
    method: &str,
    payload: &Value,
    shell: &Arc<ShellStore>,
) -> RpcResult<WsRpcOutcome> {
    let tid = required(payload, "threadId")?.to_owned();
    let db = Arc::clone(shell.sqlite());
    if method == "worktreeSetup.cancel" {
        let (_, active) = snapshot(&db, &tid)?;
        let Some(id) = active else {
            return Ok(WsRpcOutcome::Unary(json!({"cancelled":false})));
        };
        shell.cancel_worktree_setup(&tid);
        let result=shell.dispatch_command(&json!({"type":"prepared-run.fail","commandId":format!("cancel-setup:{}",crate::auth::random_hex(16)),
            "threadId":tid,"runId":id,"failure":{"class":"unknown","message":CANCELLED,"retryable":true,"code":null}}));
        return match result {
            Ok(_) => Ok(WsRpcOutcome::Unary(json!({"cancelled":true}))),
            Err(GatewayError::BadRequest { .. }) if snapshot(&db, &tid)?.1.is_none() => {
                Ok(WsRpcOutcome::Unary(json!({"cancelled":false})))
            }
            Err(err) => Err(err),
        };
    }
    let mut events = shell.subscribe_thread(&tid);
    let initial = snapshot(&db, &tid)?.0;
    let mut last = initial.clone();
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=tx.closed()=>break,
                event=events.recv()=>match event {
                    Err(broadcast::error::RecvError::Closed)=>break,
                    Ok(ev) if !matches!(ev.event.event_type.as_str(),"thread.deleted"|"thread.metadata-updated"|"run.updated"|"run.created")
                        && !(ev.event.event_type=="turn-item.updated" && ev.event.payload["input"]=="Preparing workspace")=>continue,
                    _=>{}
                }
            }
            let Ok((next, _)) = snapshot(&db, &tid) else {
                break;
            };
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
