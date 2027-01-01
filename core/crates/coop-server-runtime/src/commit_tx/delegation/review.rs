use super::*;
use coop_context_diet::{ApprovalRequestKind, scan_high_risk_redlines};

pub(super) fn authorize(
    tx: &Connection,
    cmd: &CommandEnvelope,
    thread: &Value,
    req: &Value,
    item: &Value,
) -> Result<std::result::Result<&'static str, String>> {
    let f = &cmd.command.fields;
    let parent = f["parentThreadId"]
        .as_str()
        .ok_or_else(|| reject("missing parent"))?;
    let child = &cmd.thread_id;
    if parent == child
        || thread["lineage"]["parentThreadId"] != parent
        || thread["lineage"]["relationshipToParent"] != "subagent"
        || !matches!(
            req["responseCapability"]["type"].as_str(),
            Some("live" | "local_approval")
        )
        || !matches!(
            req["kind"].as_str(),
            Some("command" | "file-change" | "permission")
        )
        || req["parentReview"]["status"] == "escalated"
        || item["requestKind"] != req["kind"]
        || item.get("appName").is_some()
        || item.get("fullAccessOverride").is_some()
    {
        return Err(reject("approval requires user review"));
    }
    let task=tx.query_row("SELECT s.subagent_id FROM orchestration_v2_projection_subagents s
        JOIN orchestration_v2_projection_threads p ON p.thread_id=s.thread_id
        JOIN orchestration_v2_projection_threads c ON c.thread_id=s.child_thread_id AND c.project_id=p.project_id
        JOIN orchestration_v2_projection_nodes n ON n.thread_id=c.thread_id AND n.node_id=?3
        JOIN orchestration_v2_projection_runs r ON r.thread_id=c.thread_id AND r.run_id=n.run_id
        WHERE s.thread_id=?1 AND s.child_thread_id=?2 AND p.archived_at IS NULL AND p.deleted_at IS NULL
        AND c.archived_at IS NULL AND c.deleted_at IS NULL AND p.runtime_mode='full-access' AND p.interaction_mode='default'
        AND json_extract(p.payload_json,'$.lineage.relationshipToParent') IS NOT 'subagent'
        AND NOT EXISTS(SELECT 1 FROM json_each(p.payload_json,'$.tags') WHERE value IN ('coop:read-only','read-only'))
        AND NOT EXISTS(SELECT 1 FROM json_each(c.payload_json,'$.tags') WHERE value IN ('coop:read-only','read-only'))
        AND s.origin='app_owned' AND s.status IN ('pending','running','waiting')
        AND coalesce(json_extract(r.payload_json,'$.delegatedTaskId'), CASE WHEN r.ordinal=1 THEN json_extract(c.payload_json,'$.forkedFrom.nodeId') END)=s.subagent_id
        AND json_extract(s.payload_json,'$.remoteChild') IS NULL AND json_extract(s.payload_json,'$.cancelledRunId') IS NULL
        AND json_extract(s.payload_json,'$.result') IS NULL AND json_extract(s.payload_json,'$.completionDelivery.state') IS NOT 'disposed'
        AND json_extract(s.payload_json,'$.approvalDelegation')='parent'
        AND (SELECT COUNT(*) FROM orchestration_v2_projection_turn_items i WHERE i.thread_id=?2 AND i.node_id=?3 AND i.type='approval_request'
             AND json_extract(i.payload_json,'$.requestId')=?4)=1",
        (parent,child,key(req,"nodeId")?,key(req,"id")?),|r|r.get::<_,String>(0)).optional()?.ok_or_else(||reject("ineligible task or parent"))?;
    let reason = f
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if f["action"] != "approve" && reason.is_none() {
        return Err(reject("reason required"));
    }
    if f["action"] == "escalate" {
        return Ok(Err(reason.unwrap_or_default().to_owned()));
    }
    if req["parentReview"]["status"] != "reviewing"
        || req["parentReview"]["parentThreadId"] != parent
    {
        return Err(reject("parent does not hold review"));
    }
    let mut stmt=tx.prepare("SELECT json_extract(q.payload_json,'$.decision') FROM orchestration_v2_projection_runtime_requests q
        JOIN orchestration_v2_projection_nodes n ON n.node_id=q.node_id AND n.thread_id=q.thread_id
        JOIN orchestration_v2_projection_runs r ON r.run_id=n.run_id AND r.thread_id=q.thread_id
        WHERE q.thread_id=?1 AND json_extract(q.payload_json,'$.resolvedBy')='parent_agent'
        AND json_extract(r.payload_json,'$.delegatedTaskId')=?2 ORDER BY q.resolved_at DESC LIMIT 10")?;
    let previous = stmt
        .query_map((child, task), |r| r.get::<_, Option<String>>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let root:String=tx.query_row("SELECT coalesce(json_extract(t.payload_json,'$.worktreePath'),p.workspace_root)
        FROM orchestration_v2_projection_threads t JOIN projection_projects p ON p.project_id=t.project_id
        WHERE t.thread_id=?1 AND p.deleted_at IS NULL AND p.archived_at IS NULL",[child],|r|r.get(0))?;
    let high_risk = |kind| {
        scan_high_risk_redlines(
            &root,
            kind,
            item["prompt"].as_str(),
            item["reason"].as_str(),
            item["detail"].as_str(),
        )
        .is_some()
    };
    if previous.len() >= 10
        || (previous.len() >= 3
            && previous[..3]
                .iter()
                .all(|d| d.as_deref() == Some("decline")))
        || (req["kind"] != "file-change" && high_risk(ApprovalRequestKind::Command))
        || (req["kind"] != "command" && high_risk(ApprovalRequestKind::FileChange))
    {
        return Ok(Err("Approval needs direct user review".into()));
    }
    match f["action"].as_str() {
        Some("approve") => Ok(Ok("accept")),
        Some("decline") => Ok(Ok("decline")),
        _ => Err(reject("invalid review action")),
    }
}
