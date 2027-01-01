use super::*;

const SCHEDULED: &str = "SELECT task_id,title,prompt,enabled,project_id,thread_id,thread_mode,
              json_remove(schedule_json,'$.signature.secret','$.signature.secretRef'),
              next_run_at,last_run_status,webhook_secret IS NOT NULL
       FROM scheduled_tasks
       WHERE (?1 IS NULL OR task_id=?1)
         AND ((?2 IS NULL AND ?3 IS NULL) OR project_id=coalesce(?2,
           (SELECT project_id FROM orchestration_v2_projection_threads
             WHERE thread_id=?3 AND archived_at IS NULL AND deleted_at IS NULL)))
       ORDER BY created_at DESC,task_id";

pub(super) fn list(shell: &ShellStore, scope: &McpInvocationScope, args: &Value) -> ResultValue {
    let caller = scope.thread.as_ref().map(|t| t.thread_id.as_str());
    let project = args["projectId"].as_str();
    let task = args["scheduledTaskId"].as_str();
    let tasks = shell
        .sqlite()
        .read(|db| {
            let mut stmt = db.prepare(SCHEDULED)?;
            let rows = stmt.query_map(rusqlite::params![task, project, caller], summary)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .map_err(|_| invalid("Could not list scheduled tasks."))?;
    Ok(json!({"tasks":tasks}))
}

fn summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let schedule: Value = serde_json::from_str(&row.get::<_, String>(7)?)
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let mut result = json!({
        "scheduledTaskId":row.get::<_,String>(0)?, "title":row.get::<_,String>(1)?,
        "prompt":row.get::<_,String>(2)?, "enabled":row.get::<_,bool>(3)?,
        "projectId":row.get::<_,String>(4)?, "boundThreadId":row.get::<_,Option<String>>(5)?,
        "freshSession":row.get::<_,Option<String>>(6)?.as_deref()==Some("fresh_session"),
        "schedule":schedule, "nextRunAt":row.get::<_,Option<String>>(8)?,
        "lastRunStatus":row.get::<_,String>(9)?
    });
    if schedule["type"] == "webhook" {
        result["webhookSignature"] = json!(if row.get::<_, bool>(10)? {
            "set"
        } else {
            "none"
        });
    }
    Ok(result)
}
