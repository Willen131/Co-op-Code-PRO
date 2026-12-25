use super::*;
use crate::ws_rpc_shell_store::ShellStore;

impl ScheduledTasks {
    pub(crate) async fn run_now(&self, id: String) -> Result<Value, GatewayError> {
        let shell = self
            .shell
            .clone()
            .ok_or_else(|| GatewayError::ServiceUnavailable {
                reason: "No scheduled task executor is attached.".into(),
            })?;
        let updates = self.updates.clone();
        tokio::task::spawn_blocking(move || execute(&shell, &updates, id, None, None))
            .await
            .map_err(internal)?
            .map_err(gateway)
    }
}

pub(super) fn execute(
    shell: &ShellStore,
    updates: &watch::Sender<()>,
    id: String,
    delivery: Option<String>,
    due: Option<String>,
) -> Db<Value> {
    let db = shell.sqlite();
    let claimed=db.submit_write(move|tx|{
        let task=store::load(tx,&id)?;
        if (due.is_some()||delivery.is_some())&&(task["enabled"]!=true
            ||due.as_ref().is_some_and(|at|task["nextRunAt"]!=*at)
            || (delivery.is_some() && task["schedule"]["type"]!="webhook")){
            return Err(invalid("Scheduled trigger changed."));
        }
        if task["schedule"]["type"]=="webhook" && delivery.is_none() {
            return Err(invalid("Webhook tasks run when their URL receives a request."));
        }
        if task["schedule"]["type"]=="fixed_time" && let Some(at)=due
            && let Some(now)=tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')
                WHERE unixepoch('subsec')-unixepoch(?,'subsec')>600",[&at],|r|r.get::<_,String>(0)).optional()?{
            let next=schedule::next(tx,&task["schedule"],&now,true)?;
            tx.execute("UPDATE scheduled_tasks SET next_run_at=?,updated_at=?,last_run_status='failed',
                last_run_error='Missed a scheduled run because the server was not running at that time.'
                WHERE task_id=? AND next_run_at=? AND last_run_status!='running'",params![next,now,id,at])?;
            return Ok(None);
        }
        let prompt=if let Some(ref key)=delivery{
            webhook::claim(tx,&task,key)?
        }else{required(&task,"prompt")?.to_owned()};
        let started:String=tx.query_row("UPDATE scheduled_tasks SET last_run_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),
            last_run_status='running',last_run_error=NULL,last_run_webhook_delivery_id=? WHERE task_id=? AND last_run_status!='running' RETURNING last_run_at",
            params![delivery,id],|r|r.get(0)).optional()?.ok_or_else(||invalid("Task is already running."))?;
        Ok(Some((task,started,prompt)))
    })?;
    updates.send_replace(());
    let Some((task, started, prompt)) = claimed else {
        return Ok(Value::Null);
    };
    let outcome = dispatch(shell, &task, &prompt);
    let result=db.submit_write(move|tx|{
        let id=required(&task,"id")?;
        let current=store::load(tx,id)?;
        if current["createdAt"]!=task["createdAt"]||current["lastRunAt"]!=started||current["lastRunStatus"]!="running"{
            return Err(invalid("Scheduled task changed during execution."));
        }
        let now:String=tx.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')",[],|r|r.get(0))?;
        let schedule=&current["schedule"];
        let next=if schedule["type"]=="once" {
            schedule["runAt"].as_str().filter(|s|*s>started.as_str() && current["enabled"]==true).map(str::to_owned)
        } else {schedule::next(tx,schedule,&now,current["enabled"]==true)?};
        let (thread_id,status,error)=match outcome{
            Ok(tid)=>(Some(tid),"succeeded",None),
            Err(reason)=>(None,"failed",Some(reason)),
        };
        let bind=current["threadMode"]!="new_thread"&&task["threadMode"]==current["threadMode"]&&task["projectId"]==current["projectId"]&&current["threadId"].is_null();
        tx.execute("UPDATE scheduled_tasks SET updated_at=?,next_run_at=?,last_run_status=?,last_run_error=?,run_count=run_count+1,
            thread_id=CASE WHEN ? THEN ? ELSE thread_id END WHERE task_id=?",
            params![now,next,status,error,bind,thread_id,id])?;
        if task["schedule"]["type"]=="webhook" {
            if error.is_some(){
                tx.execute("DELETE FROM scheduled_task_webhook_replay_keys WHERE task_id=?1 AND delivery_id=(
                    SELECT last_run_webhook_delivery_id FROM scheduled_tasks WHERE task_id=?1)",[id])?;
            }
            tx.execute("UPDATE scheduled_task_webhook_deliveries SET outcome=CASE WHEN ? IS NULL THEN outcome ELSE 'dispatch_failed' END,error=?
              WHERE delivery_id=(SELECT last_run_webhook_delivery_id FROM scheduled_tasks WHERE task_id=?)",params![error,error,id])?;
            tx.execute("DELETE FROM scheduled_task_webhook_pending WHERE delivery_id=(SELECT last_run_webhook_delivery_id FROM scheduled_tasks WHERE task_id=?)",[id])?;
        }
        Ok(json!({"task":store::load(tx,id)?,"threadId":thread_id}))
    });
    updates.send_replace(());
    result
}

fn resolve_preset(home: &std::path::Path, preset_id: &str) -> Result<Value, &'static str> {
    let settings = crate::ws_rpc_settings::SettingsStore::open(home).snapshot();
    settings["agentPresets"]
        .as_array()
        .and_then(|presets| {
            presets
                .iter()
                .find(|p| p["id"].as_str() == Some(preset_id))
                .cloned()
        })
        .ok_or("The configured preset cannot be resolved.")
}

fn dispatch(shell: &ShellStore, task: &Value, prompt: &str) -> Result<String, &'static str> {
    if prompt.trim().is_empty() || prompt.encode_utf16().count() > 120000 {
        return Err("Invalid rendered prompt.");
    }
    let mut effective_prompt = prompt.to_owned();
    let mut effective_model = task["modelSelection"].clone();
    if let Some(preset_id) = task["presetId"].as_str().filter(|s| !s.trim().is_empty()) {
        let preset = resolve_preset(shell.home_dir(), preset_id)?;
        if preset["modelSelection"].is_object() {
            effective_model = preset["modelSelection"].clone();
        }
        if let Some(inst) = preset["instructions"]
            .as_str()
            .or_else(|| preset["systemPrompt"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            effective_prompt = format!("{inst}\n\n{effective_prompt}");
        }
    } else if !task["presetId"].is_null() {
        return Err("The configured preset cannot be resolved.");
    }
    if effective_prompt.encode_utf16().count() > 120000 {
        return Err("Invalid rendered prompt.");
    }
    let command = format!("scheduled:{}", random_hex(16));
    let message = format!("msg:{command}");
    let project = task["projectId"].as_str().ok_or("Missing task project.")?;
    let task_id = task["id"].as_str().ok_or("Missing task id.")?;
    let bound = task["threadId"].as_str();
    let valid=shell.sqlite().read(|db|Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM projection_projects WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL)
        AND (?2 IS NULL OR EXISTS(SELECT 1 FROM orchestration_v2_projection_threads WHERE thread_id=?2 AND project_id=?1
         AND deleted_at IS NULL AND archived_at IS NULL AND runtime_mode=?3 AND interaction_mode=?4))",
        params![project,bound,task["runtimeMode"].as_str(),task["interactionMode"].as_str()],|r|r.get::<_,bool>(0))?))
        .map_err(|_|"Could not verify task destination.")?;
    if !valid {
        return Err("Project or thread unavailable, or permission mode changed.");
    }
    if let Some(tid) = bound {
        shell
            .dispatch_internal_command(&json!({
                "type": "message.dispatch",
                "threadId": tid,
                "commandId": command,
                "messageId": message,
                "scheduledTaskId": task_id,
                "text": effective_prompt,
                "attachments": [],
                "freshContext": task["threadMode"] == "fresh_session",
                "createdBy": "system",
                "creationSource": "server",
                "dispatchMode": {"type": "queue_after_active"}
            }))
            .map_err(|_| "Scheduled message rejected.")?;
        return Ok(tid.to_owned());
    }
    let mut strategy = task["workspaceStrategy"].clone();
    if strategy["type"] == "worktree" {
        strategy["branch"] = json!(format!("scheduled/{}", random_hex(10)));
    }
    let thread_id = format!("thread_{command}");
    let result = shell.launch_thread_internal(&json!({
        "commandId": command,
        "threadId": thread_id,
        "projectId": project,
        "title": task["title"],
        "workspaceStrategy": strategy,
        "runtimeMode": task["runtimeMode"],
        "interactionMode": task["interactionMode"],
        "modelSelection": effective_model,
        "createdBy": "system",
        "creationSource": "server",
        "initialMessage": {
            "messageId": message,
            "scheduledTaskId": task_id,
            "text": effective_prompt,
            "attachments": [],
            "createdBy": "system",
            "creationSource": "server"
        }
    }));
    let result = result.map_err(|_| "Scheduled launch rejected.")?;
    result["threadId"]
        .as_str()
        .map(str::to_owned)
        .ok_or("Scheduled thread missing.")
}
