use coop_contracts::OrchestrationDomainEvent;
use coop_provider_claude::DRIVER_KIND;
use coop_sqlite::SqliteError;

pub(crate) fn project(
    db: &rusqlite::Connection,
    ev: &OrchestrationDomainEvent,
) -> Result<(), SqliteError> {
    let p = &ev.payload;
    let tid = &ev.base.thread_id;
    let reject = || SqliteError::WriteRejected {
        reason: "Claude session owner changed".into(),
    };
    if p["appThreadId"] != *tid
        || p["driver"] != DRIVER_KIND
        || !p["providerInstanceId"].is_string()
        || p["providerInstanceId"].as_str() != ev.base.provider_instance_id.as_deref()
    {
        return Err(reject());
    }
    let id = p["id"].as_str().ok_or_else(reject)?;
    let session = p["providerSessionId"].as_str().ok_or_else(reject)?;
    let changed=db.execute(
        "INSERT INTO orchestration_v2_projection_provider_threads
          (provider_thread_id,thread_id,provider,provider_session_id,status,first_run_ordinal,last_run_ordinal,
          updated_at,payload_json,driver,provider_instance_id)
         VALUES (?1,?2,?9,?3,?4,?5,?6,?7,?8,'claudeAgent',?9)
         ON CONFLICT(provider_thread_id) DO UPDATE SET driver=excluded.driver,status=excluded.status,provider_session_id=excluded.provider_session_id,
           last_run_ordinal=excluded.last_run_ordinal,updated_at=excluded.updated_at,
           payload_json=CASE
             WHEN json_type(excluded.payload_json,'$.contextUsage')='object'
               THEN json_remove(excluded.payload_json,'$.postCompactionPending')
             WHEN json_type(excluded.payload_json,'$.postCompactionPending')='true'
               THEN excluded.payload_json
             WHEN json_type(payload_json,'$.contextUsage')='object'
               THEN json_set(excluded.payload_json,'$.contextUsage',json_extract(payload_json,'$.contextUsage'))
             WHEN json_type(payload_json,'$.postCompactionPending')='true'
               THEN json_set(excluded.payload_json,'$.postCompactionPending',json('true'))
             ELSE excluded.payload_json END
         WHERE thread_id=excluded.thread_id AND provider_instance_id=excluded.provider_instance_id
           AND (provider_session_id IS NULL OR provider_session_id=excluded.provider_session_id
             OR (status IN ('idle','stopped','error')
                 AND ((last_run_ordinal<=excluded.last_run_ordinal AND json_extract(payload_json,'$.nativeThreadRef.nativeId') IS NULL)
                      OR (last_run_ordinal<excluded.last_run_ordinal AND json_extract(payload_json,'$.nativeThreadRef.nativeId')=json_extract(excluded.payload_json,'$.nativeThreadRef.nativeId')))))",
         (id,tid,session,p["status"].as_str(),p["firstRunOrdinal"].as_i64(),p["lastRunOrdinal"].as_i64(),&ev.base.occurred_at,p.to_string(),p["providerInstanceId"].as_str()))?;
    if changed != 1 {
        return Err(reject());
    }
    if db.execute(
        "UPDATE orchestration_v2_projection_threads SET active_provider_thread_id=?2,
          payload_json=json_set(payload_json,'$.activeProviderThreadId',?2)
         WHERE thread_id=?1 AND deleted_at IS NULL AND coalesce(provider_instance_id,default_provider)=?4
           AND EXISTS (SELECT 1 FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND provider_thread_id=?2 AND run_id=?3)",
         (tid,id,ev.base.run_id.as_deref(),p["providerInstanceId"].as_str()))?!=1 {return Err(reject());}
    Ok(())
}
