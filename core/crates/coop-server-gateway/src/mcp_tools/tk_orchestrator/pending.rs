//! Bind an agent's question to its own thread or the run delegated to its child.
use super::*;
use coop_primitives::RuntimeMode;

impl ShellStore {
    // The public WS dismiss decoder drops the MCP ceiling and expected kind.
    // Keep both in the writer transaction, just as for runtime-request.respond.
    pub(crate) fn dismiss_mcp_question(
        &self,
        tid: &str,
        id: &str,
        ceiling: RuntimeMode,
    ) -> ResultValue {
        let result = self
            .event_sink()
            .decide_and_commit(coop_orchestrator::CommandEnvelope {
                command_id: format!("mcp:dismiss:{}", random_hex(16)),
                thread_id: tid.to_owned(),
                command: coop_contracts::OrchestrationCommand {
                    command_type: "thread.user-input.dismiss".into(),
                    fields: [
                        ("requestId".into(), json!(id)),
                        ("expectedRequestKind".into(), json!("user_input")),
                    ]
                    .into_iter()
                    .collect(),
                },
                occurred_at: crate::auth_schema::format_unix_secs_rfc3339(
                    crate::auth::unix_now_secs(),
                ),
                existing_receipt: None,
                max_runtime_mode_ceiling: Some(ceiling),
                parent_read_only: false,
            })
            .map_err(|_| invalid("Question dismissal refused."))?;
        self.publish_direct(&result, tid);
        Ok(json!({"sequence":result.result_sequence.as_i64()}))
    }
}

const QUESTIONS: &str = "
    SELECT q.runtime_request_id, q.node_id
    FROM orchestration_v2_projection_runtime_requests q
    JOIN orchestration_v2_projection_threads t ON t.thread_id=q.thread_id
    WHERE q.thread_id=?1 AND q.kind='user_input' AND q.status='pending'
      AND t.deleted_at IS NULL AND t.archived_at IS NULL
      AND json_extract(q.payload_json,'$.id')=q.runtime_request_id
      AND json_extract(q.payload_json,'$.nodeId')=q.node_id
      AND json_extract(q.payload_json,'$.kind')=q.kind
      AND json_extract(q.payload_json,'$.status')=q.status
      AND coalesce(json_extract(q.payload_json,'$.threadId'),q.thread_id)=q.thread_id
      AND json_extract(q.payload_json,'$.responseCapability.type') IN ('live','message')
      AND (?2 IS NULL OR ?2=t.thread_id OR (
        json_extract(t.payload_json,'$.lineage.relationshipToParent')='subagent'
        AND json_extract(t.payload_json,'$.lineage.parentThreadId')=?2
        AND EXISTS (
          SELECT 1 FROM orchestration_v2_projection_nodes n
          JOIN orchestration_v2_projection_runs r ON r.thread_id=n.thread_id AND r.run_id=n.run_id
          JOIN orchestration_v2_projection_subagents s ON s.child_thread_id=n.thread_id
            AND s.subagent_id=json_extract(r.payload_json,'$.delegatedTaskId')
          JOIN orchestration_v2_projection_threads p ON p.thread_id=s.thread_id
          WHERE n.thread_id=q.thread_id AND n.node_id=q.node_id
            AND s.thread_id=?2 AND s.origin='app_owned' AND p.project_id=t.project_id
            AND p.archived_at IS NULL AND p.deleted_at IS NULL
            AND (json_extract(q.payload_json,'$.responseCapability.type')='message'
              OR (s.status IN ('pending','running','waiting')
                AND r.status IN ('starting','running','waiting','preparing')
                AND json_extract(s.payload_json,'$.result') IS NULL))
            AND json_extract(s.payload_json,'$.remoteChild') IS NULL
            AND json_extract(s.payload_json,'$.cancelledRunId') IS NULL
            AND json_extract(s.payload_json,'$.completionDelivery.state') IS NOT 'disposed'
        )
      ))";

pub(super) async fn call(
    services: &Services,
    shell: &ShellStore,
    scope: &McpInvocationScope,
    args: &Value,
) -> ResultValue {
    let caller = scope.thread.as_ref().map(|t| t.thread_id.as_str());
    let tid = match args.get("threadId") {
        Some(_) => required(args, "threadId")?,
        None => caller.ok_or_else(denied)?,
    };
    let action = required(args, "action")?;
    if tid != tid.trim() || (action != "respond" && args.get("answers").is_some()) {
        return Err(invalid("Invalid question arguments."));
    }
    if action == "list" {
        let ids = shell
            .sqlite()
            .read(|db| {
                let mut stmt = db.prepare_cached(&format!(
                    "{QUESTIONS} ORDER BY q.created_at,q.runtime_request_id"
                ))?;
                Ok(stmt
                    .query_map((tid, caller), |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .map_err(|_| denied())?;
        return Ok(json!({"requestIds":ids}));
    }
    let id = required(args, "requestId")?;
    let ceiling = if matches!(action, "respond" | "cancel") {
        let target = services.require_writes_thread(scope, tid).await?;
        Some(
            serde_json::from_value::<RuntimeMode>(target["runtimeMode"].clone())
                .map_err(|_| denied())?,
        )
    } else {
        None
    };
    let raw: Option<String> = shell
        .sqlite()
        .read(|db| {
            let sql = format!(
                "SELECT i.payload_json FROM ({QUESTIONS} AND q.runtime_request_id=?3) AS request
                 LEFT JOIN orchestration_v2_projection_turn_items i
                   ON i.thread_id=?1 AND i.node_id=request.node_id AND i.type='user_input_request'
                   AND json_extract(i.payload_json,'$.requestId')=request.runtime_request_id"
            );
            Ok(db.query_row(&sql, (tid, caller, id), |r| r.get(0))?)
        })
        .map_err(|_| invalid("Question not pending."))?;
    if action == "cancel" {
        return shell.dismiss_mcp_question(tid, id, ceiling.ok_or_else(denied)?);
    }
    let item: Value =
        serde_json::from_str(raw.as_deref().ok_or_else(denied)?).map_err(|_| denied())?;
    if !item["questions"].is_array() {
        return Err(invalid("Missing question details."));
    }
    if action == "read" {
        return Ok(json!({"requestId":id,"questions":item["questions"]}));
    }
    if action != "respond" || !args["answers"].is_object() {
        return Err(invalid("Answers required."));
    }
    let cmd = json!({"type":"runtime-request.respond","commandId":random_hex(16),
        "threadId":tid,"requestId":id,"answers":args["answers"],
        "maxRuntimeModeCeiling":ceiling,"expectedRequestKind":"user_input"});
    shell.dispatch_command(&cmd).map_err(|err| match err {
        crate::GatewayError::BadRequest { reason } => invalid(&reason),
        _ => invalid("Question response refused."),
    })
}
