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
    let Some((mut task, started, prompt)) = claimed else {
        return Ok(Value::Null);
    };
    let outcome = dispatch(shell, &mut task, &prompt);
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
        let bind = current["presetId"] == task["presetId"] && current["threadMode"] != "new_thread"
            && task["threadMode"] == current["threadMode"] && task["projectId"] == current["projectId"]
            && current["threadId"].is_null();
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

fn dispatch(shell: &ShellStore, task: &mut Value, prompt: &str) -> Result<String, String> {
    if prompt.trim().is_empty() || prompt.encode_utf16().count() > 120000 {
        return Err("Invalid rendered prompt.".into());
    }
    let settings = crate::provider_option_sanitizer::selection_settings(shell.home_dir());
    let saved = task["presetId"].clone();
    let preset = presets::apply(task, &settings, &saved)?;
    let read_only = preset.as_ref().is_some_and(|p| p.read_only);
    if !read_only && (task["silentOnPass"] == true || !task["localEventKind"].is_null()) {
        return Err("Silent or local-event checks require a read-only preset.".into());
    }
    let effective_prompt = preset
        .as_ref()
        .map_or_else(|| prompt.to_owned(), |p| p.prompt(prompt));
    let mut effective_model = preset
        .as_ref()
        .and_then(|p| p.model_selection.clone())
        .unwrap_or_else(|| task["modelSelection"].clone());
    if effective_prompt.encode_utf16().count() > 120000 {
        return Err("Invalid rendered prompt.".into());
    }
    if effective_model.get("instanceId").is_none()
        && let Some(provider) = effective_model["provider"].as_str()
    {
        effective_model["instanceId"] = json!(provider);
    }
    // Saved tasks and presets can predate today's catalog. Their options
    // still need to be valid for the configured driver.
    crate::provider_option_sanitizer::sanitize_selection(
        shell.home_dir(),
        &settings,
        &mut effective_model,
        None,
        true,
        false,
    )
    .map_err(|_| "Invalid scheduled model selection or provider options.")?;
    if effective_model["instanceId"] == "antigravity" && effective_model["model"] == "gemini-direct"
    {
        return Err("Scheduled tasks cannot launch an external direct runner.".into());
    }
    let command = format!("scheduled:{}", random_hex(16));
    let message = format!("msg:{command}");
    let project = task["projectId"].as_str().ok_or("Missing task project.")?;
    let task_id = task["id"].as_str().ok_or("Missing task id.")?;
    let bound = task["threadId"].as_str();
    shell
        .sqlite()
        .read(|db| {
            let available: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM projection_projects
             WHERE project_id=?1 AND deleted_at IS NULL AND archived_at IS NULL)",
                [project],
                |r| r.get(0),
            )?;
            if !available {
                return Err(invalid("The scheduled task project is unavailable."));
            }
            if let Some(tid) = bound {
                presets::check_binding(
                    db,
                    tid,
                    project,
                    preset.as_ref(),
                    Some((&task["runtimeMode"], &task["interactionMode"])),
                )?;
            }
            Ok(())
        })
        .map_err(|error| match error {
            SqliteError::WriteRejected { reason } => reason,
            _ => "Could not verify task destination.".into(),
        })?;
    if let Some(tid) = bound {
        let mut request = json!({
            "type": "message.dispatch",
            "threadId": tid,
            "commandId": command,
            "messageId": message,
            "scheduledTaskId": task_id,
            "modelSelection": effective_model,
            "text": effective_prompt,
            "attachments": [],
            "freshContext": task["threadMode"] == "fresh_session",
            "createdBy": "system",
            "creationSource": "server",
            "dispatchMode": {"type": "queue_after_active"}
        });
        presets::attach(&mut request, task, preset.as_ref());
        shell
            .dispatch_internal_command(&request)
            .map_err(|_| "Scheduled message rejected.")?;
        return Ok(tid.to_owned());
    }
    let mut strategy = task["workspaceStrategy"].clone();
    if strategy["type"] == "worktree" {
        strategy["branch"] = json!(format!("scheduled/{}", random_hex(10)));
    }
    let thread_id = format!("thread_{command}");
    let mut request = json!({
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
    });
    presets::attach(&mut request, task, preset.as_ref());
    let result = shell
        .launch_thread_internal(&request)
        .map_err(|_| "Scheduled launch rejected.")?;
    result["threadId"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "Scheduled thread missing.".into())
}

#[tokio::test]
async fn ordinary_task_rechecks_direct_destination_before_dispatch()
-> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    struct Home(std::path::PathBuf);
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let home = Home(std::env::temp_dir().join(format!("scheduled-direct-{}", random_hex(12))));
    std::fs::create_dir_all(&home.0)?;
    let db = Arc::new(SqliteKernel::open(&home.0.join("state.sqlite"))?);
    let shell = ShellStore::new(Arc::clone(&db), home.0.clone());
    shell.allow_unattached_runs();
    shell.mutate_project(&json!({
        "type":"project.create","projectId":"project","title":"Tasks","workspaceRoot":home.0
    }))?;
    let local = json!({"instanceId":"codex","model":"gpt-5.4"});
    let direct = json!({"instanceId":"antigravity","model":"gemini-direct"});
    let tid = "destination";
    shell.dispatch_command(&json!({
        "type":"thread.create","threadId":tid,"commandId":"create","projectId":"project",
        "title":"Destination","modelSelection":local,"runtimeMode":"approval-required",
        "interactionMode":"default"
    }))?;
    let task = json!({
        "commandId":"ordinary","title":"Check","prompt":"Check changes","enabled":false,"threadId":tid,
        "projectId":"project","threadMode":"continue","workspaceStrategy":{"type":"root"},
        "schedule":{"type":"interval","everyMs":120000},"modelSelection":local,
        "runtimeMode":"approval-required","interactionMode":"default"
    });
    let save = |input: Value| {
        db.submit_write(move |tx| store::mutate(tx, "scheduledTasks.upsert", &input, &json!({})))
    };
    let saved = save(task)?;
    let id = required(&saved["task"], "id")?;
    let updates = watch::channel(()).0;
    let run = || execute(&shell, &updates, id.to_owned(), None, None);
    assert_eq!(saved["task"]["threadId"], tid);
    // Model a task saved before its target was taken over by a Direct session.
    db.submit_write(|tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runs
             (run_id,thread_id,ordinal,provider,provider_instance_id,status,requested_at,payload_json)
             VALUES ('direct-run:active','destination',1,'antigravity','antigravity','running','1',
               json_object('id','direct-run:active','ordinal',1,'status','running',
                 'providerInstanceId','antigravity','rootNodeId','external'))",
            [],
        )?;
        Ok(())
    })?;
    let blocked = || -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let before = shell.current_sequence();
        assert!(save(saved["task"].clone()).is_err());
        let result = run()?;
        assert_eq!(result["task"]["lastRunStatus"], "failed", "{result}");
        assert!(required(&result["task"], "lastRunError")?.contains("direct runner"));
        assert!(result["threadId"].is_null());
        // Exercise the writer independently of the scheduler's earlier read.
        let stale = shell.dispatch_internal_command(&json!({
            "type":"message.dispatch","threadId":tid,"commandId":random_hex(16),
            "scheduledTaskId":id,"modelSelection":local,"createdBy":"system",
            "messageId":random_hex(16),"text":"Stale task","attachments":[],
            "dispatchMode":{"type":"queue_after_active"}
        }));
        assert!(stale.is_err_and(|e| e.to_string().contains("direct runner")));
        assert_eq!(shell.current_sequence(), before);
        Ok(())
    };
    blocked()?;
    db.submit_write(|tx| {
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET status='completed',
             payload_json=json_set(payload_json,'$.status','completed') WHERE run_id='direct-run:active'",
            [],
        )?;
        Ok(())
    })?;
    let select = |model: &Value| {
        shell.dispatch_internal_command(&json!({
            "type":"thread.model-selection.set","threadId":tid,"commandId":random_hex(16),
            "modelSelection":model
        }))
    };
    select(&direct)?;
    blocked()?;
    select(&local)?;
    let resumed = run()?;
    assert_eq!(resumed["task"]["lastRunStatus"], "succeeded", "{resumed}");
    assert_eq!(resumed["threadId"], tid);
    let ceilings = db.read(|conn| {
        Ok(conn.query_row(
            "SELECT json_extract(payload_json, '$.presetRuntimeModeCeiling'),
                    json_extract(payload_json, '$.presetInteractionModeCeiling')
             FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id!='direct-run:active'",
            [tid],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?)
    })?;
    assert_eq!(ceilings, ("approval-required".into(), "default".into()));
    let mut unbound = saved["task"].clone();
    unbound["threadId"] = Value::Null;
    unbound["modelSelection"] = direct;
    let before = shell.current_sequence();
    assert!(dispatch(&shell, &mut unbound, "Check").is_err_and(|e| e.contains("direct runner")));
    assert_eq!(shell.current_sequence(), before);
    Ok(())
}
