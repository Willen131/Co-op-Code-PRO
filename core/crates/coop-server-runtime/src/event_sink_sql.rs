//! Transactional SQLite helpers for orchestration_events, projections, receipts, and outbox
//! Operates inside coop-sqlite transactions via inherent methods; never re-enters SqliteKernel

use coop_contracts::OrchestrationDomainEvent;
use coop_orchestrator::{OutboxEffectType, ReceiptStatus};
use coop_primitives::EventSequence;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequencedEvent {
    pub sequence: EventSequence,
    pub aggregate_kind: String,
    pub stream_id: String,
    pub stream_version: i64,
    pub command_id: Option<String>,
    pub event: OrchestrationDomainEvent,
}

#[derive(Debug, Clone, Default)]
pub struct OutboxCancelFilter {
    pub thread_id: String,
    pub effect_types: Vec<OutboxEffectType>,
    pub effect_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExistingReceiptState {
    Absent,
    Accepted(EventSequence),
    Rejected(String),
    Conflict {
        expected_aggregate_id: String,
        actual_aggregate_id: String,
    },
}

pub(crate) fn status_str(status: ReceiptStatus) -> &'static str {
    match status {
        ReceiptStatus::Accepted => "accepted",
        ReceiptStatus::Rejected => "rejected",
    }
}

pub(crate) fn json_str<'a>(val: &'a Value, key: &str) -> &'a str {
    val.get(key).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn json_opt_str<'a>(val: &'a Value, key: &str) -> Option<&'a str> {
    val.get(key).and_then(Value::as_str)
}

pub(crate) fn json_opt_i64(val: &Value, key: &str) -> Option<i64> {
    val.get(key).and_then(Value::as_i64)
}

pub(crate) fn json_bool_int(val: &Value, key: &str) -> i64 {
    i64::from(val.get(key).and_then(Value::as_bool).unwrap_or(false))
}

macro_rules! sql_check_receipt {
    ($tx:expr, $command_id:expr, $expected_agg:expr, $expected_type:expr) => {{
        let mut stmt = $tx.prepare(
            "SELECT aggregate_id, status, result_sequence, error, command_type \
             FROM orchestration_command_receipts WHERE command_id = ?1",
        )?;
        let mut rows = stmt.query_map([$command_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
            ))
        })?;
        match rows.next().transpose()? {
            None => crate::event_sink_sql::ExistingReceiptState::Absent,
            Some((agg, _, _, _, _)) if agg != $expected_agg => {
                crate::event_sink_sql::ExistingReceiptState::Conflict {
                    expected_aggregate_id: agg,
                    actual_aggregate_id: $expected_agg.to_owned(),
                }
            }
            Some((_, _, _, _, Some(ty))) if ty != $expected_type => {
                return Err(coop_sqlite::SqliteError::WriteRejected {
                    reason: format!("commandId conflict: already used for {ty}"),
                });
            }
            Some((_, status, _, err, _)) if status == "rejected" => {
                crate::event_sink_sql::ExistingReceiptState::Rejected(
                    err.unwrap_or_else(|| String::from("rejected")),
                )
            }
            Some((_, _, seq, _, _)) => crate::event_sink_sql::ExistingReceiptState::Accepted(
                coop_primitives::EventSequence(seq),
            ),
        }
    }};
}

// A migrated or compacted database can have a watermark above the unified event log.
pub const NEXT_EVENT_SEQUENCE: &str = "SELECT MAX(
    COALESCE((SELECT seq FROM sqlite_sequence WHERE name='orchestration_events'),0),
    COALESCE((SELECT MAX(sequence) FROM orchestration_v2_events),0),
    COALESCE((SELECT MAX(last_sequence) FROM orchestration_v2_projection_metadata),0)
) + 1";

macro_rules! sql_append_event {
    ($tx:expr, $ev:expr, $agg_kind:expr, $stream_id:expr, $cmd_id:expr, $actor:expr) => {{
        sql_append_event!(
            $tx,
            $ev,
            $agg_kind,
            $stream_id,
            $cmd_id,
            $actor,
            None::<&str>
        )
    }};
    ($tx:expr, $ev:expr, $agg_kind:expr, $stream_id:expr, $cmd_id:expr, $actor:expr, $pre_json:expr) => {{
        let next_ver: i64 = $tx.query_row(
            "SELECT COALESCE(MAX(stream_version), 0) + 1 FROM orchestration_events \
             WHERE aggregate_kind = ?1 AND stream_id = ?2",
            ($agg_kind, $stream_id),
            |r| r.get(0),
        )?;
        let payload_json: std::borrow::Cow<'_, str> = match $pre_json {
            Some(pre) => std::borrow::Cow::Borrowed(pre),
            None => std::borrow::Cow::Owned(serde_json::to_string(&$ev.payload).map_err(|e| {
                coop_sqlite::SqliteError::WriteRejected {
                    reason: format!("serialize event payload: {e}"),
                }
            })?),
        };
        let meta_json = serde_json::to_string(&$ev.base).map_err(|e| {
            coop_sqlite::SqliteError::WriteRejected {
                reason: format!("serialize event base: {e}"),
            }
        })?;
        let sequence: i64 =
            $tx.query_row(crate::event_sink_sql::NEXT_EVENT_SEQUENCE, [], |r| r.get(0))?;
        $tx.execute(
            "INSERT INTO orchestration_events \
             (event_id, aggregate_kind, stream_id, stream_version, event_type, occurred_at, \
              command_id, causation_event_id, correlation_id, actor_kind, payload_json, \
              metadata_json, application_event_version, sequence) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, ?9, ?10, 2, ?11)",
            (
                $ev.base.id.as_str(),
                $agg_kind,
                $stream_id,
                next_ver,
                $ev.event_type.as_str(),
                $ev.base.occurred_at.as_str(),
                $cmd_id,
                $actor,
                payload_json.as_ref(),
                meta_json.as_str(),
                sequence,
            ),
        )?;
        let seq = $tx.last_insert_rowid();
        (seq, next_ver, payload_json)
    }};
}

pub(crate) use sql_append_event;
pub(crate) use sql_check_receipt;

mod thread;
pub mod skills;
pub(crate) use thread::updated_thread;

macro_rules! sql_apply_projection {
    ($tx:expr, $ev:expr, $seq:expr, $payload_json:expr) => {{
        use crate::event_sink_sql::{json_bool_int, json_opt_i64, json_opt_str, json_str};
        let p = &$ev.payload;
        let tid = $ev.base.thread_id.as_str();
        let occ = $ev.base.occurred_at.as_str();
        // The log stores patches. Subscribers replace the entire thread, so retain
        // its exact state at this sequence before the next mutation in the batch.
        let mut published_thread = None;
        match $ev.event_type.as_str() {
            "provider-session.updated" => {
                $tx.execute("UPDATE orchestration_v2_projection_provider_sessions SET status=?3,updated_at=?4,payload_json=?5
                    WHERE thread_id=?1 AND provider_session_id=?2",(tid,json_str(p,"id"),json_str(p,"status"),occ,$payload_json))?;
            }
            "checkpoint.captured" if matches!(p["status"].as_str(), Some("ready" | "missing")) => {
                crate::provider_execution::checkpoint::project($tx, &$ev)?;
            }
            "checkpoint.captured" if p["status"]=="stale" => {
                crate::event_sink::commit_tx::rollback::project($tx, &$ev)?;
            }
            "provider-thread.updated" if $ev.base.id.starts_with("evt:rollback-result:") => {
                crate::event_sink::commit_tx::rollback::project($tx, &$ev)?;
            }
            "provider-thread.updated" if $ev.base.run_id.is_some() && $ev.base.driver.as_deref()==Some("claudeAgent") && p["providerSessionId"].is_string() => {
                crate::provider_execution::claude::project($tx,&$ev)?;
            }
            "provider-thread.updated" | "checkpoint-scope.created" => {
                crate::event_sink::commit_tx::queue::project($tx, &$ev)?;
            }
            "thread.provider-switched" | "provider-session.detached" | "context-transfer.created" | "context-transfer.updated" | "context-handoff.updated" => {
                crate::event_sink::commit_tx::branch::project_branch($tx,&$ev)?;
            }
            "runtime-request.updated" | "subagent.updated" => {
                crate::event_sink::commit_tx::delegation::project($tx, &$ev)?;
                crate::provider_execution::native::questions::project($tx, &$ev)?;
            }
            "thread.created" => {
                let project_id = json_str(p, "projectId");
                let title = json_str(p, "title");
                let provider = json_opt_str(p, "defaultProvider").or_else(|| json_opt_str(p,"providerInstanceId")).unwrap_or("codex");
                let rmode = json_opt_str(p, "runtimeMode").unwrap_or("full-access");
                let imode = json_opt_str(p, "interactionMode").unwrap_or("default");
                let created = json_opt_str(p, "createdAt").unwrap_or(occ);
                $tx.execute(
                    "INSERT INTO orchestration_v2_projection_threads \
                     (thread_id, project_id, title, default_provider, runtime_mode, \
                      interaction_mode, active_provider_thread_id, created_at, updated_at, \
                      archived_at, deleted_at, payload_json, provider_instance_id) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL, ?10, ?11) \
                     ON CONFLICT(thread_id) DO UPDATE SET \
                      title = excluded.title, updated_at = excluded.updated_at, \
                      payload_json = excluded.payload_json",
                    (
                        tid,
                        project_id,
                        title,
                        provider,
                        rmode,
                        imode,
                        json_opt_str(p, "activeProviderThreadId"),
                        created,
                        occ,
                        $payload_json,
                        $ev.base.provider_instance_id.as_deref(),
                    ),
                )?;
            }
            "thread.model-selection-updated" if p.get("id").is_some() && p.get("projectId").is_some() => {
                $tx.execute(
                    "UPDATE orchestration_v2_projection_threads SET \
                     default_provider = COALESCE(?2, default_provider), \
                     provider_instance_id = COALESCE(?2, provider_instance_id), \
                     active_provider_thread_id = ?3, updated_at = ?4, payload_json = ?5 \
                     WHERE thread_id = ?1",
                    (
                        tid,
                        json_opt_str(p, "providerInstanceId"),
                        json_opt_str(p, "activeProviderThreadId"),
                        occ,
                        $payload_json,
                    ),
                )?;
            }
            "thread.pull-request-synced" | "thread.pull-request-link-updated" | "thread.issue-synced"
            | "thread.guest-share-updated" | "thread.metadata-updated" | "thread.archived" | "thread.unarchived"
            | "thread.settled" | "thread.unsettled" | "thread.snoozed" | "thread.unsnoozed"
            | "thread.auto-settle-set" | "thread.pinned" | "thread.unpinned" | "thread.pin-reordered"
            | "thread.active-reordered" | "thread.tags-updated" | "thread.visited" | "thread.marked-unread"
            | "thread.runtime-mode-updated" | "thread.interaction-mode-updated" | "thread.model-selection-updated" => {
                let raw: Option<String> = $tx.query_row(
                    "SELECT (SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1)",
                    [tid],|r|r.get(0))?;
                if let Some(raw) = raw {
                    let next = crate::event_sink_sql::updated_thread(&raw,&$ev)?;
                    $tx.execute("UPDATE orchestration_v2_projection_threads SET
                        title=COALESCE(?2,title),runtime_mode=COALESCE(?3,runtime_mode),
                        interaction_mode=COALESCE(?4,interaction_mode),
                        active_provider_thread_id=CASE WHEN ?6='thread.metadata-updated' AND json_type(?8,'$.activeProviderThreadId')='null' THEN NULL ELSE active_provider_thread_id END,
                        updated_at=CASE WHEN ?6 IN ('thread.visited','thread.marked-unread','thread.pull-request-link-updated') THEN updated_at WHEN ?6 IN ('thread.metadata-updated','thread.pull-request-synced','thread.issue-synced') THEN COALESCE(json_extract(?7,'$.updatedAt'),updated_at) ELSE ?5 END,
                        archived_at=CASE WHEN ?6='thread.archived' THEN ?5 WHEN ?6='thread.unarchived' THEN NULL ELSE archived_at END,
                        payload_json=?7 WHERE thread_id=?1",
                        (tid,json_opt_str(p,"title"),json_opt_str(p,"runtimeMode"),json_opt_str(p,"interactionMode"),
                        occ,$ev.event_type.as_str(),next.to_string(),$payload_json))?;
                    if !matches!($ev.event_type.as_str(), "thread.visited" | "thread.pull-request-link-updated") {
                        published_thread = Some(next);
                    }
                }
            }
            "thread.deleted" => {
                let raw: Option<String> = $tx.query_row(
                    "SELECT (SELECT payload_json FROM orchestration_v2_projection_threads WHERE thread_id=?1)",
                    [tid], |r| r.get(0))?;
                if let Some(raw) = raw {
                    published_thread = Some(crate::event_sink_sql::updated_thread(&raw, &$ev)?);
                }
                $tx.execute("DELETE FROM provider_session_runtime WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_skill_usages WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_context_transfers WHERE target_thread_id=?1 OR source_thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_thread_launch_workflows WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_legacy_imports WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM mcp_app_model_context WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_runs WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_run_attempts WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_provider_turns WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_subagents WHERE thread_id=?1 OR child_thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_runtime_requests WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_provider_session_bindings WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_provider_sessions WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_checkpoints WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_checkpoint_scopes WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_turn_item_positions WHERE thread_id=?1",[tid])?;
                $tx.execute(
                    "INSERT OR IGNORE INTO orchestration_v2_deleted_thread_ids (thread_id) VALUES (?1)",
                    [tid],
                )?;
                $tx.execute(
                    "DELETE FROM orchestration_v2_projection_turn_items WHERE thread_id = ?1",
                    [tid],
                )?;
                $tx.execute("DELETE FROM orchestration_v2_projection_turn_item_counts WHERE thread_id=?1",[tid])?;
                $tx.execute("DELETE FROM orchestration_v2_projection_thread_item_counts WHERE thread_id=?1",[tid])?;
                $tx.execute(
                    "DELETE FROM orchestration_v2_projection_messages WHERE thread_id = ?1",
                    [tid],
                )?;
                $tx.execute(
                    "DELETE FROM orchestration_v2_projection_nodes WHERE thread_id = ?1",
                    [tid],
                )?;
                $tx.execute(
                    "DELETE FROM orchestration_v2_projection_plans WHERE thread_id = ?1",
                    [tid],
                )?;
                $tx.execute(
                    "DELETE FROM orchestration_v2_projection_threads WHERE thread_id = ?1",
                    [tid],
                )?;
            }
            "run.created" | "run.updated" => {
                let provider = json_str(p,"providerInstanceId");
                if p["status"] == "starting" && p["providerThreadId"].is_string() {
                    $tx.execute("UPDATE orchestration_v2_projection_threads SET active_provider_thread_id=?2,payload_json=json_set(payload_json,'$.activeProviderThreadId',?2) WHERE thread_id=?1 AND COALESCE(provider_instance_id, default_provider)=?3",(tid,p["providerThreadId"].as_str(),provider))?;
                }
                let id = json_str(p,"id");
                if $ev.event_type == "run.created" {
                    $tx.execute("INSERT INTO orchestration_v2_projection_runs
                    (run_id,thread_id,ordinal,provider,provider_thread_id,status,requested_at,completed_at,payload_json,provider_instance_id)
                    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?4)",
                    (id,tid,json_opt_i64(p,"ordinal"),provider,json_opt_str(p,"providerThreadId"),json_str(p,"status"),
                    json_opt_str(p,"requestedAt").unwrap_or(occ),json_opt_str(p,"completedAt"),$payload_json))?;
                } else {
                    let n = $tx.execute("UPDATE orchestration_v2_projection_runs SET status=?3,completed_at=?4,provider_thread_id=json_extract(?5,'$.providerThreadId'),payload_json=?5
                        WHERE run_id=?1 AND thread_id=?2",
                        (id,tid,json_str(p,"status"),json_opt_str(p,"completedAt"),$payload_json))?;
                    if n==0 { return Err(coop_sqlite::SqliteError::WriteRejected {reason:format!("unknown run {id}")}); }
                }
                $tx.execute("UPDATE orchestration_v2_projection_threads SET updated_at=?1 WHERE thread_id=?2",(occ,tid))?;
            }
            "provider-turn.updated" => {
                crate::event_sink_sql::provider_turn::project($tx, &$ev, $payload_json)?;
            }
            "run-attempt.updated" => {
                let count = $tx.execute("UPDATE orchestration_v2_projection_run_attempts
                    SET status=?3,provider_turn_id=?4,provider_thread_id=json_extract(?5,'$.providerThreadId'),payload_json=?5 WHERE attempt_id=?1 AND thread_id=?2",
                    (json_str(p,"id"),tid,json_str(p,"status"),json_opt_str(p,"providerTurnId"),$payload_json))?;
                if count==0 { return Err(coop_sqlite::SqliteError::WriteRejected { reason:"unknown run attempt".into() }); }
            }
            "run-attempt.created" => {
                $tx.execute("INSERT INTO orchestration_v2_projection_run_attempts
                    (attempt_id,thread_id,run_id,attempt_ordinal,root_node_id,provider,provider_thread_id,provider_turn_id,status,payload_json,provider_instance_id)
                    VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?6)",
                    (json_str(p,"id"),tid,json_str(p,"runId"),json_opt_i64(p,"attemptOrdinal"),json_str(p,"rootNodeId"),
                    json_str(p,"providerInstanceId"),json_str(p,"providerThreadId"),json_opt_str(p,"providerTurnId"),json_str(p,"status"),$payload_json))?;
            }
            "message.updated" => {
                crate::event_sink_sql::skills::project($tx, &$ev)?;
                let id = json_opt_str(p, "id").unwrap_or($ev.base.id.as_str());
                let role = json_opt_str(p, "role").unwrap_or("assistant");
                let streaming = json_bool_int(p, "streaming");
                let created = json_opt_str(p, "createdAt").unwrap_or(occ);
                $tx.execute(
                    "INSERT INTO orchestration_v2_projection_messages \
                     (message_id, thread_id, run_id, node_id, role, streaming, created_at, \
                      updated_at, payload_json, search_text) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                     ON CONFLICT(message_id) DO UPDATE SET \
                      run_id=excluded.run_id,node_id=excluded.node_id,streaming = excluded.streaming, updated_at = excluded.updated_at, search_text=excluded.search_text, \
                      payload_json = excluded.payload_json",
                    (
                        id,
                        tid,
                        $ev.base.run_id.as_deref(),
                        $ev.base.node_id.as_deref(),
                        role,
                        streaming,
                        created,
                        occ,
                        $payload_json,
                        json_opt_str(p,"text"),
                    ),
                )?;
            }
            "node.updated" => {
                let id = json_opt_str(p, "id").unwrap_or($ev.base.id.as_str());
                let root = json_opt_str(p, "rootNodeId").unwrap_or(id);
                let kind = json_opt_str(p, "kind").unwrap_or("turn");
                let status = json_opt_str(p, "status").unwrap_or("running");
                $tx.execute(
                    "INSERT INTO orchestration_v2_projection_nodes \
                     (node_id, thread_id, run_id, parent_node_id, root_node_id, kind, status, \
                      provider_thread_id, provider_turn_id, runtime_request_id, checkpoint_scope_id, \
                      started_at, completed_at, payload_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?11, ?12, ?13, json_extract(?10,'$.checkpointScopeId'), ?8, ?9, ?10) \
                     ON CONFLICT(node_id) DO UPDATE SET \
                      provider_turn_id=excluded.provider_turn_id, runtime_request_id=excluded.runtime_request_id, \
                      checkpoint_scope_id=excluded.checkpoint_scope_id, \
                      status = excluded.status, completed_at = excluded.completed_at, \
                      payload_json = excluded.payload_json",
                    (
                        id,
                        tid,
                        $ev.base.run_id.as_deref(),
                        json_opt_str(p, "parentNodeId"),
                        root,
                        kind,
                        status,
                        json_opt_str(p, "startedAt"),
                        json_opt_str(p, "completedAt"),
                        $payload_json,
                        json_opt_str(p, "providerThreadId"),
                        json_opt_str(p, "providerTurnId"),
                        json_opt_str(p, "runtimeRequestId"),
                    ),
                )?;
            }
            "plan.updated" => {
                let id = json_opt_str(p, "id").unwrap_or($ev.base.id.as_str());
                let node_id = json_opt_str(p, "nodeId")
                    .or($ev.base.node_id.as_deref())
                    .unwrap_or("root");
                let kind = json_opt_str(p, "kind").unwrap_or("todo_list");
                let status = json_opt_str(p, "status").unwrap_or("active");
                $tx.execute(
                    "INSERT INTO orchestration_v2_projection_plans \
                     (plan_id, thread_id, run_id, node_id, kind, status, payload_json) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                     ON CONFLICT(plan_id) DO UPDATE SET \
                      status = excluded.status, payload_json = excluded.payload_json",
                    (id, tid, $ev.base.run_id.as_deref(), node_id, kind, status, $payload_json),
                )?;
            }
            "turn-item.updated" | "turn_item.updated" => {
                crate::event_sink_sql::skills::project($tx, &$ev)?;
                let id = json_opt_str(p, "id").unwrap_or($ev.base.id.as_str());
                let ordinal_opt = json_opt_i64(p, "ordinal");
                let kind = json_opt_str(p, "type").unwrap_or("assistant_message");
                let status_opt = json_opt_str(p, "status");
                $tx.execute(
                    "INSERT INTO orchestration_v2_projection_turn_items \
                     (turn_item_id, thread_id, run_id, node_id, provider_thread_id, \
                      provider_turn_id, parent_item_id, ordinal, type, status, updated_at, payload_json) \
                     VALUES (?1, ?2, ?3, ?4, ?11, json_extract(?10,'$.providerTurnId'), ?5, COALESCE(?6, 0), ?7, COALESCE(?8, 'running'), ?9, ?10) \
                     ON CONFLICT(turn_item_id) DO UPDATE SET \
                      run_id=excluded.run_id,node_id=excluded.node_id,provider_thread_id=excluded.provider_thread_id,provider_turn_id=excluded.provider_turn_id,ordinal = COALESCE(?6, orchestration_v2_projection_turn_items.ordinal), \
                      status = COALESCE(?8, orchestration_v2_projection_turn_items.status), \
                      updated_at = excluded.updated_at, payload_json = excluded.payload_json",
                    (
                        id,
                        tid,
                        $ev.base.run_id.as_deref(),
                        $ev.base.node_id.as_deref(),
                        json_opt_str(p, "parentItemId"),
                        ordinal_opt,
                        kind,
                        status_opt,
                        occ,
                        $payload_json,
                        json_opt_str(p,"providerThreadId"),
                    ),
                )?;
            }
            _ => {}
        }
        $tx.execute(
            "INSERT INTO orchestration_v2_projection_metadata \
             (projection_name, schema_version, last_sequence, updated_at) \
             VALUES ('thread-projections', 2, ?1, ?2) \
             ON CONFLICT(projection_name) DO UPDATE SET \
              last_sequence = MAX(last_sequence, excluded.last_sequence), \
              updated_at = excluded.updated_at",
            ($seq, occ),
        )?;
        published_thread
    }};
}

pub(crate) use sql_apply_projection;

pub(crate) mod provider_turn;

#[path = "event_sink_sql_outbox.rs"]
mod outbox;
pub(crate) use outbox::{cancel_terminal_replies, sql_cancel_outbox, sql_enqueue_outbox, sql_upsert_receipt};
