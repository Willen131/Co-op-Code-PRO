//! Each checkpoint summarizes changes since the preceding snapshot of this run.
use super::*;

pub(super) fn root_scope(s: &Session) -> String {
    format!("scope:{}", s.run)
}

pub(super) fn checkpoint_scope(s: &Session, id: &Value, manual: bool, ordinal: u64) -> Value {
    let kind = if manual { "manual" } else { "root_run" };
    json!({"id":id,"threadId":s.thread,"runId":s.run,"nodeId":s.node,
        "parentScopeId":manual.then(||root_scope(s)),"providerThreadId":null,"kind":kind,
        "ordinalWithinParent":ordinal,"advancesAppRunCount":!manual,"cwd":strip_verbatim(&s.root),"createdAt":now()})
}

pub(super) async fn capture(
    s: &Session,
    scope: &str,
    ordinal: u64,
    parent: Option<(&str, &str)>,
    app_run: Option<u64>,
) -> ResultValue {
    let vcs = VcsEngine::new();
    let cwd = strip_verbatim(&s.root);
    let cp = vcs
        .capture_checkpoint_reporting(&cwd, scope, ordinal, |path, bytes| {
            tracing::warn!(
                path,
                bytes,
                "Skipping oversized untracked file in checkpoint"
            );
        })
        .await
        .map_err(error)?;
    let mut payload = json!({"id":format!("checkpoint:{scope}:{ordinal}"),"threadId":s.thread,"scopeId":scope,
        "runId":s.run,"nodeId":s.node,"parentCheckpointId":parent.map(|(id,_)|id),"ordinalWithinScope":ordinal,
        "appRunOrdinal":app_run,"ref":cp.checkpoint_ref,"status":"ready",
        "files":[],"capturedAt":now()});
    if let Some((_, baseline)) = parent {
        let diff = match vcs
            .diff_checkpoints(&cwd, baseline, &cp.checkpoint_ref)
            .await
        {
            Ok(diff) => diff,
            Err(err) => {
                tracing::warn!(scope, ordinal, %err, "Direct checkpoint diff failed");
                return Ok(payload);
            }
        };
        let files = diff.files.into_iter().map(|file| {
            let mut row = json!({
                "path":file.path,"kind":file.kind,"additions":file.insertions.unwrap_or_default(),
                "deletions":file.deletions.unwrap_or_default()
            });
            if let Some(old) = file.old_path {
                row["oldPath"] = json!(old);
            }
            row
        });
        payload["files"] = Value::Array(files.collect());
        payload = coop_orchestrator::cap_checkpoint_files(&payload);
    }
    Ok(payload)
}

pub(super) fn record(events: &mut Events, s: &Session, cp: Value) {
    let mut card = direct::item(
        s,
        json!({"type":"checkpoint","checkpointId":cp["id"],
        "scopeId":cp["scopeId"],"files":cp["files"]}),
    );
    if let Some(total) = cp.get("filesTotal") {
        card["filesTotal"] = total.clone();
    }
    events.push(("checkpoint.captured", cp));
    events.push(("turn-item.updated", card));
}

pub(super) fn owned_checkpoint(
    ctx: &ExternalMcpContext,
    s: &Session,
    id: &str,
) -> Result<String, McpError> {
    let (scope, ordinal, reference): (String, u64, String) = ctx
        .shell
        .sqlite()
        .read(|db| {
            Ok(db
                .query_row(
                    "SELECT scope_id,ordinal_within_scope,json_extract(payload_json,'$.ref')
                     FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1 AND run_id=?2
                       AND node_id=?3 AND checkpoint_id=?4 AND status='ready'",
                    (&s.thread, &s.run, &s.node, id),
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?)
        })
        .map_err(error)?
        .ok_or_else(denied)?;
    if reference != checkpoint_ref_for_scope(&scope, ordinal) {
        return Err(denied());
    }
    Ok(reference)
}

pub(in crate::external_mcp) async fn checkpoint(
    ctx: &ExternalMcpContext,
    s: &Session,
    args: &Value,
) -> ResultValue {
    if args.get("checkpointId").is_some() {
        let id = required(args, "checkpointId")?;
        owned_checkpoint(ctx, s, id)?;
        return Ok(json!({"threadId":s.thread,"checkpointId":id,"status":"ready"}));
    }
    let manual = format!("manual:{}", s.run);
    let (id, reference, ordinal) = previous(ctx, s)?;
    let cp = capture(s, &manual, ordinal, Some((&id, &reference)), None).await?;
    let mut events = vec![];
    if ordinal == 1 {
        events.push((
            "checkpoint-scope.created",
            checkpoint_scope(s, &cp["scopeId"], true, 0),
        ));
    }
    let id = cp["id"].clone();
    record(&mut events, s, cp);
    let sequence = direct::commit(ctx, s, events).await?;
    Ok(json!({"threadId":s.thread,"checkpointId":id,"status":"ready","sequence":sequence}))
}

// Only the current run's root baseline and its own manual snapshots can be restored.
fn previous(ctx: &ExternalMcpContext, s: &Session) -> Result<(String, String, u64), McpError> {
    let (id, ordinal): (String, u64) = ctx
        .shell
        .sqlite()
        .read(|db| {
            Ok(db.query_row(
                "SELECT checkpoint_id,ordinal_within_scope FROM orchestration_v2_projection_checkpoints
                 WHERE thread_id=?1 AND run_id=?2 AND status='ready'
                   AND ((scope_id=?3 AND ordinal_within_scope=0) OR scope_id=?4)
                 ORDER BY ordinal_within_scope DESC LIMIT 1",
                (&s.thread,&s.run,root_scope(s),format!("manual:{}",s.run)),
                |r| Ok((r.get(0)?,r.get(1)?)),
            ).optional()?)
        })
        .map_err(error)?
        .ok_or_else(|| error("No Git baseline for this session"))?;
    let reference = owned_checkpoint(ctx, s, &id)?;
    Ok((id, reference, ordinal + 1))
}

pub(super) async fn terminal(
    ctx: &ExternalMcpContext,
    s: &Session,
    scope: &str,
    ordinal: u64,
) -> ResultValue {
    let (id, reference, _) = previous(ctx, s)?;
    capture(s, scope, 1, Some((&id, &reference)), Some(ordinal)).await
}
