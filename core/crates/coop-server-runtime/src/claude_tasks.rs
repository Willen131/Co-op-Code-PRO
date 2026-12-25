//! Bind native task control to the exact live Claude process that owns the projection.
use coop_provider_claude::ClaudeTaskControl;
use coop_sqlite::SqliteKernel;
use parking_lot::Mutex;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};

#[derive(Default, Clone)]
pub struct ClaudeTasks(
    Arc<Mutex<HashMap<String, Arc<Live>>>>,
    Arc<Mutex<HashMap<String, tokio::sync::watch::Sender<Value>>>>,
);

struct Live {
    thread: String,
    provider_thread: String,
    instance: String,
    control: ClaudeTaskControl,
}

#[must_use]
pub struct Binding {
    registry: ClaudeTasks,
    session: String,
    live: Arc<Live>,
}

impl Drop for Binding {
    fn drop(&mut self) {
        let mut sessions = self.registry.0.lock();
        if sessions
            .get(&self.session)
            .is_some_and(|v| Arc::ptr_eq(v, &self.live))
        {
            sessions.remove(&self.session);
        }
    }
}

const LIMIT: Duration = Duration::from_secs(15);
type Result<T> = std::result::Result<T, &'static str>;

impl ClaudeTasks {
    pub fn suggestions(&self, thread: &str) -> tokio::sync::watch::Receiver<Value> {
        let mut active = self.1.lock();
        active.retain(|_, sender| sender.receiver_count() > 0);
        active
            .entry(thread.to_owned())
            .or_insert_with(|| tokio::sync::watch::channel(Value::Null).0)
            .subscribe()
    }

    pub(crate) fn suggestion_target(
        &self,
        thread: &str,
    ) -> Option<tokio::sync::watch::Sender<Value>> {
        let mut active = self.1.lock();
        active.retain(|_, sender| sender.receiver_count() > 0);
        active.get(thread).cloned()
    }

    pub fn register(
        &self,
        session: &str,
        thread: &str,
        provider_thread: &str,
        instance: &str,
        control: ClaudeTaskControl,
    ) -> Binding {
        let live = Arc::new(Live {
            thread: thread.into(),
            provider_thread: provider_thread.into(),
            instance: instance.into(),
            control,
        });
        self.0.lock().insert(session.into(), live.clone());
        Binding {
            registry: self.clone(),
            session: session.into(),
            live,
        }
    }

    fn lookup(&self, session: &str, thread: &str, pt: &str, instance: &str) -> Result<Arc<Live>> {
        self.0
            .lock()
            .get(session)
            .filter(|v| v.thread == thread && v.provider_thread == pt && v.instance == instance)
            .cloned()
            .ok_or("unavailable")
    }

    pub async fn await_background_tasks(
        &self,
        db: &SqliteKernel,
        thread: &str,
        session: &str,
        instance: &str,
        ids: &[String],
        waiting: bool,
    ) -> Result<Value> {
        if !(1..=20).contains(&ids.len()) || ids.iter().any(|id| id.trim().is_empty()) {
            return Err("invalid_request");
        }
        let (pt,driver,native)=db.read(|conn|Ok(conn.query_row(
            "SELECT p.provider_thread_id,p.driver,json_extract(p.payload_json,'$.nativeThreadRef.nativeId')
             FROM orchestration_v2_projection_threads t JOIN orchestration_v2_projection_provider_threads p
             ON t.thread_id=p.thread_id AND p.provider_thread_id=t.active_provider_thread_id
             WHERE t.thread_id=?1 AND t.deleted_at IS NULL AND p.provider_session_id=?2
             AND p.provider_instance_id=?3 AND COALESCE(t.provider_instance_id,t.default_provider)=?3",
            (thread,session,instance),|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional()?))
            .map_err(|_|"unavailable")?.ok_or("unavailable")?;
        if driver != "claudeAgent" {
            return Err("unsupported");
        }
        let live = self.lookup(session, thread, &pt, instance)?;
        let matched = tokio::time::timeout(
            LIMIT,
            live.control.await_background_tasks(&native, ids, waiting),
        )
        .await
        .map_err(|_| "failed")?
        .map_err(|_| "failed")?;
        if waiting && matched.is_empty() {
            return Err("unmatched");
        }
        let unmatched: Vec<_> = ids.iter().filter(|id| !matched.contains(id)).collect();
        Ok(json!({"matched":matched,"unmatched":unmatched}))
    }

    pub async fn stop_workflow(
        &self,
        db: &SqliteKernel,
        thread: &str,
        subagent: &str,
        expected_modes: Option<(&str, &str)>,
    ) -> Result<()> {
        let (rm,im,task,provider,pt)=db.read(|conn|Ok(conn.query_row(
            "SELECT t.runtime_mode,t.interaction_mode,s.payload_json,p.payload_json,p.provider_thread_id
             FROM orchestration_v2_projection_threads t LEFT JOIN orchestration_v2_projection_subagents s
               ON s.thread_id=t.thread_id AND s.subagent_id=?2 AND s.status='running'
             LEFT JOIN orchestration_v2_projection_runs r ON r.thread_id=t.thread_id AND r.run_id=s.run_id
             LEFT JOIN orchestration_v2_projection_provider_threads p ON p.thread_id=t.thread_id
               AND p.provider_thread_id=coalesce(s.provider_thread_id,r.provider_thread_id)
               AND p.provider_instance_id=s.provider_instance_id AND p.driver=s.driver
               AND p.provider_session_id=json_extract(p.payload_json,'$.providerSessionId')
             WHERE t.thread_id=?1 AND t.deleted_at IS NULL",
            (thread,subagent),|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,
                r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?))).optional()?))
            .map_err(|_|"unavailable")?.ok_or("unavailable")?;
        if expected_modes.is_some_and(|m| m != (rm.as_str(), im.as_str())) {
            return Err("unavailable");
        }
        let task: Value =
            serde_json::from_str(&task.ok_or("not-running")?).map_err(|_| "not-running")?;
        if task["id"] != subagent
            || task["threadId"] != thread
            || task["status"] != "running"
            || !task["workflow"].is_object()
        {
            return Err("not-running");
        }
        if task["origin"] != "provider_native" || task["driver"] != "claudeAgent" {
            return Err("unsupported");
        }
        let provider: Value =
            serde_json::from_str(&provider.ok_or("unavailable")?).map_err(|_| "unavailable")?;
        let pt = pt.ok_or("unavailable")?;
        if provider["id"] != pt
            || provider["appThreadId"] != thread
            || provider["driver"] != "claudeAgent"
            || task["providerInstanceId"] != provider["providerInstanceId"]
            || task["providerThreadId"].as_str().is_some_and(|id| id != pt)
        {
            return Err("unavailable");
        }
        let session = id(&provider["providerSessionId"])?;
        let native = id(&provider["nativeThreadRef"]["nativeId"])?;
        let task_id = id(&task["nativeTaskRef"]["nativeId"])?;
        let live = self.lookup(session, thread, &pt, id(&provider["providerInstanceId"])?)?;
        tokio::time::timeout(LIMIT, live.control.stop_task(native, task_id))
            .await
            .map_err(|_| "stop-failed")?
            .map_err(|_| "stop-failed")
    }
}

fn id(v: &Value) -> Result<&str> {
    v.as_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or("unavailable")
}
