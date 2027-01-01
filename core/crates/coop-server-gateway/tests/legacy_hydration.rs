use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use coop_mcp::McpOAuthEngine;
use coop_server_gateway::auth::{AuthService, random_hex, scoped_cookie_name, unix_now_secs};
use coop_server_gateway::auth_schema::AUTH_ADMIN_CLIENT_SCOPES;
use coop_server_gateway::http_routes::GatewayRouter;
use coop_server_gateway::keybindings_store::{
    load_keybindings_snapshot, remove_keybinding_file, upsert_keybinding_file,
};
use coop_server_gateway::mobile_files::{MobileFilesConfig, MobileFilesService};
use coop_server_gateway::origin_guard::{OriginGuardConfig, ServerMode};
use coop_server_gateway::provider_hydration::build_providers_snapshot_for_home;
use coop_server_gateway::settings_secrets::{
    SECRET_REDACTED, provider_auth_slot, provider_env_slot, text_generator_slot,
    usage_monitor_slot,
};
use coop_server_gateway::tailscale::TailscaleController;
use coop_server_gateway::ws_rpc::WsRpcHub;
use coop_server_gateway::ws_rpc_settings::SettingsStore;
use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_server_gateway::ws_voice::{DefaultVoiceStreamBackend, DeviceHubProxy, VoiceWsState};
use coop_server_gateway::{GatewayState, LiveWsRpcConfig, LiveWsRpcDispatcher};
use coop_server_runtime::ServerSecretStore;
use coop_server_runtime::coop_pty::PtySessionPool;
use coop_sqlite::SqliteKernel;
use parking_lot::RwLock;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!("coop-legacy-hyd-{tag}-{}", random_hex(8)));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(input: &str) -> String {
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(input.as_bytes()) {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn seed_post_107_db(sqlite: &SqliteKernel) -> TestResult {
    sqlite.submit_write(|tx| {
        // Unified orchestration_events with application_event_version=2 + metadata watermark
        tx.execute(
            "INSERT INTO orchestration_events \
             (sequence, event_id, aggregate_kind, stream_id, stream_version, event_type, \
              occurred_at, actor_kind, payload_json, metadata_json, application_event_version) \
             VALUES (420, 'ev_420', 'thread', 't_active', 1, 'thread.created', \
                     '2026-10-01T10:00:00Z', 'user', '{}', '{}', 2)",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_metadata \
             (projection_name, schema_version, last_sequence, updated_at) \
             VALUES ('event-log-deleted-through', 2, 500, '2026-10-01T10:05:00Z')",
            [],
        )?;
        // Projects (ordered by created_at ASC, project_id ASC; includes project_icon_json & archivedAt)
        tx.execute(
            "INSERT INTO projection_projects \
             (project_id, title, workspace_root, scripts_json, created_at, updated_at, \
              default_model_selection_json, default_thread_env_mode, favicon_path, auto_pull, \
              project_icon_json, pinned_at, archived_at, has_custom_title) \
             VALUES ('p_alpha', 'Alpha Repo', '/ws/alpha', '[{\"id\":\"dev\",\"name\":\"Dev\",\"command\":\"npm run dev\"}]', \
                     '2026-09-01T00:00:00Z', '2026-10-01T00:00:00Z', \
                     '{\"instanceId\":\"antigravity\",\"model\":\"gemini-4-neon\",\"options\":[]}', \
                     'worktree', '/ws/alpha/favicon.ico', 1, \
                     '{\"kind\":\"emoji\",\"value\":\"🚀\"}', '2026-09-10T00:00:00Z', NULL, 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO projection_projects \
             (project_id, title, workspace_root, scripts_json, created_at, updated_at, archived_at) \
             VALUES ('p_beta', 'Beta Archived', '/ws/beta', '[]', \
                     '2026-09-02T00:00:00Z', '2026-10-02T00:00:00Z', '2026-10-02T00:00:00Z')",
            [],
        )?;
        Ok(())
    })?;
    seed_threads_and_details(sqlite)
}

fn seed_threads_and_details(sqlite: &SqliteKernel) -> TestResult {
    let active_payload = json!({
        "createdBy": "user",
        "creationSource": "desktop",
        "id": "t_active",
        "projectId": "p_alpha",
        "title": "Investigate SQLite Hydration",
        "providerInstanceId": "antigravity",
        "modelSelection": { "instanceId": "antigravity", "model": "gemini-4-neon", "options": [] },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": "fix/hydration",
        "worktreePath": "/ws/alpha-wt",
        "pinnedAt": "2026-10-01T10:10:00Z",
        "snoozedUntil": "2026-10-05T00:00:00Z",
        "tags": ["hotfix", "backend"],
        "linkedPullRequest": { "number": 42, "title": "Fix hydration", "url": "https://example.test/pr/42" },
        "titleRenamed": true,
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": "t_active" },
        "forkedFrom": null,
        "settledOverride": null,
        "settledAt": null,
        "lastVisitedAt": "2026-10-01T10:12:00Z",
        "createdAt": "2026-10-01T10:00:00Z",
        "updatedAt": "2026-10-01T10:15:00Z",
        "archivedAt": null,
        "deletedAt": null
    })
    .to_string();
    let fork_payload = json!({
        "createdBy": "user",
        "creationSource": "desktop",
        "id": "t_fork",
        "projectId": "p_alpha",
        "title": "Forked Investigation",
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-6-luna", "options": [] },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "lineage": { "parentThreadId": "t_active", "relationshipToParent": "fork", "rootThreadId": "t_active" },
        "forkedFrom": { "type": "run", "threadId": "t_active", "runId": "run_1" },
        "createdAt": "2026-10-01T11:00:00Z",
        "updatedAt": "2026-10-01T11:05:00Z",
        "archivedAt": null,
        "deletedAt": null
    })
    .to_string();
    let archived_payload = json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": "t_archived",
        "projectId": "p_alpha",
        "title": "Old Archived Thread",
        "providerInstanceId": "claudeAgent",
        "modelSelection": { "instanceId": "claudeAgent", "model": "claude-sonnet", "options": [] },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": "t_archived" },
        "forkedFrom": null,
        "settledOverride": "settled",
        "settledAt": "2026-09-20T00:00:00Z",
        "createdAt": "2026-09-15T00:00:00Z",
        "updatedAt": "2026-09-20T00:00:00Z",
        "archivedAt": "2026-09-21T00:00:00Z",
        "deletedAt": null
    })
    .to_string();
    sqlite.submit_write(move |tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_threads \
             (thread_id, project_id, title, default_provider, runtime_mode, interaction_mode, \
              active_provider_thread_id, created_at, updated_at, archived_at, deleted_at, \
              payload_json, provider_instance_id) VALUES \
             ('t_active', 'p_alpha', 'Investigate SQLite Hydration', 'antigravity', 'full-access', 'default', \
              'pt_1', '2026-10-01T10:00:00Z', '2026-10-01T10:15:00Z', NULL, NULL, ?1, 'antigravity'), \
             ('t_fork', 'p_alpha', 'Forked Investigation', 'codex', 'full-access', 'default', \
              NULL, '2026-10-01T11:00:00Z', '2026-10-01T11:05:00Z', NULL, NULL, ?2, 'codex'), \
             ('t_archived', 'p_alpha', 'Old Archived Thread', 'claudeAgent', 'full-access', 'default', \
              NULL, '2026-09-15T00:00:00Z', '2026-09-20T00:00:00Z', '2026-09-21T00:00:00Z', NULL, ?3, 'claudeAgent'), \
             ('t_deleted', 'p_alpha', 'Deleted Thread', 'codex', 'full-access', 'default', \
              NULL, '2026-09-01T00:00:00Z', '2026-09-02T00:00:00Z', NULL, '2026-09-03T00:00:00Z', '{}', 'codex')",
            (&active_payload, &fork_payload, &archived_payload),
        )?;
        Ok(())
    })?;
    seed_all_16_tables(sqlite)
}

fn seed_all_16_tables(sqlite: &SqliteKernel) -> TestResult {
    sqlite.submit_write(|tx| {
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runs \
             (run_id, thread_id, ordinal, provider, provider_thread_id, status, requested_at, completed_at, payload_json, provider_instance_id) VALUES \
             ('run_1', 't_active', 1, 'antigravity', 'pt_1', 'completed', '2026-10-01T10:01:00Z', '2026-10-01T10:05:00Z', \
              '{\"id\":\"run_1\",\"ordinal\":1,\"status\":\"completed\",\"requestedAt\":\"2026-10-01T10:01:00Z\",\"startedAt\":\"2026-10-01T10:01:01Z\",\"completedAt\":\"2026-10-01T10:05:00Z\"}', 'antigravity'), \
             ('run_2_rb', 't_active', 2, 'antigravity', 'pt_1', 'rolled_back', '2026-10-01T10:06:00Z', '2026-10-01T10:07:00Z', \
              '{\"id\":\"run_2_rb\",\"ordinal\":2,\"status\":\"rolled_back\",\"requestedAt\":\"2026-10-01T10:06:00Z\",\"completedAt\":\"2026-10-01T10:07:00Z\"}', 'antigravity'), \
             ('run_fork_1', 't_fork', 1, 'codex', NULL, 'completed', '2026-10-01T11:01:00Z', '2026-10-01T11:02:00Z', \
              '{\"id\":\"run_fork_1\",\"ordinal\":1,\"status\":\"completed\",\"requestedAt\":\"2026-10-01T11:01:00Z\",\"completedAt\":\"2026-10-01T11:02:00Z\"}', 'codex')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_run_attempts \
             (attempt_id, thread_id, run_id, attempt_ordinal, root_node_id, provider, provider_thread_id, provider_turn_id, status, payload_json, provider_instance_id) VALUES \
             ('att_1', 't_active', 'run_1', 1, 'node_1', 'antigravity', 'pt_1', 'pturn_1', 'completed', \
              '{\"id\":\"att_1\",\"runId\":\"run_1\",\"rootNodeId\":\"node_1\",\"status\":\"completed\"}', 'antigravity')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_nodes \
             (node_id, thread_id, run_id, parent_node_id, root_node_id, kind, status, started_at, payload_json) VALUES \
             ('node_1', 't_active', 'run_1', NULL, 'node_1', 'root', 'completed', '2026-10-01T10:01:01Z', \
              '{\"id\":\"node_1\",\"kind\":\"root\",\"status\":\"completed\"}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_subagents \
             (subagent_id, thread_id, run_id, parent_node_id, provider, provider_thread_id, child_thread_id, origin, status, started_at, updated_at, payload_json, driver, provider_instance_id) VALUES \
             ('sub_1', 't_active', 'run_1', 'node_1', 'codex', NULL, 't_child', 'delegated', 'completed', '2026-10-01T10:02:00Z', '2026-10-01T10:03:00Z', \
              '{\"id\":\"sub_1\",\"threadId\":\"t_active\",\"status\":\"completed\"}', 'codex', 'codex')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_provider_sessions \
             (provider_session_id, thread_id, provider, status, model, updated_at, payload_json, driver, provider_instance_id) VALUES \
             ('ps_1', 't_active', 'antigravity', 'ready', 'gemini-4-neon', '2026-10-01T10:05:00Z', \
              '{\"id\":\"ps_1\",\"providerInstanceId\":\"antigravity\",\"status\":\"ready\",\"updatedAt\":\"2026-10-01T10:05:00Z\"}', 'antigravity', 'antigravity')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_provider_threads \
             (provider_thread_id, thread_id, owner_node_id, provider, provider_session_id, status, first_run_ordinal, last_run_ordinal, updated_at, payload_json, driver, provider_instance_id) VALUES \
             ('pt_1', 't_active', NULL, 'antigravity', 'ps_1', 'active', 1, 1, '2026-10-01T10:05:00Z', \
              '{\"id\":\"pt_1\",\"appThreadId\":\"t_active\",\"providerInstanceId\":\"antigravity\",\"goal\":{\"title\":\"Fix hydration\"}}', 'antigravity', 'antigravity')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_provider_turns \
             (provider_turn_id, thread_id, provider_thread_id, node_id, run_attempt_id, ordinal, status, started_at, completed_at, payload_json) VALUES \
             ('pturn_1', 't_active', 'pt_1', 'node_1', 'att_1', 1, 'completed', '2026-10-01T10:01:01Z', '2026-10-01T10:05:00Z', \
              '{\"id\":\"pturn_1\",\"ordinal\":1,\"status\":\"completed\"}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_runtime_requests \
             (runtime_request_id, thread_id, node_id, provider_turn_id, kind, status, created_at, payload_json) VALUES \
             ('req_1', 't_active', 'node_1', 'pturn_1', 'approval', 'pending', '2026-10-01T10:04:00Z', \
              '{\"id\":\"req_1\",\"kind\":\"approval\",\"status\":\"pending\",\"createdAt\":\"2026-10-01T10:04:00Z\"}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages \
             (message_id, thread_id, run_id, node_id, role, streaming, created_at, updated_at, payload_json, search_text) VALUES \
             ('msg_u1', 't_active', 'run_1', 'node_1', 'user', 0, '2026-10-01T10:01:00Z', '2026-10-01T10:01:00Z', \
              '{\"id\":\"msg_u1\",\"role\":\"user\",\"createdBy\":\"user\",\"text\":\"Please hydrate historical quantum widgets\",\"updatedAt\":\"2026-10-01T10:01:00Z\"}', \
              NULL), \
             ('msg_a1', 't_active', 'run_1', 'node_1', 'assistant', 0, '2026-10-01T10:03:00Z', '2026-10-01T10:03:00Z', \
              '{\"id\":\"msg_a1\",\"role\":\"assistant\",\"text\":\"Hydrated all 16 tables cleanly!\",\"updatedAt\":\"2026-10-01T10:03:00Z\"}', \
              'Hydrated all 16 tables cleanly!')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_plans \
             (plan_id, thread_id, run_id, node_id, kind, status, payload_json) VALUES \
             ('plan_1', 't_active', 'run_1', 'node_1', 'proposed_plan', 'active', \
              '{\"id\":\"plan_1\",\"kind\":\"proposed_plan\",\"status\":\"active\",\"title\":\"Hydration Plan\"}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_turn_items \
             (turn_item_id, thread_id, run_id, node_id, provider_thread_id, provider_turn_id, parent_item_id, ordinal, type, status, updated_at, payload_json) VALUES \
             ('ti_1', 't_active', 'run_1', 'node_1', 'pt_1', 'pturn_1', NULL, 1, 'user_message', 'completed', '2026-10-01T10:01:00Z', \
              '{\"id\":\"ti_1\",\"threadId\":\"t_active\",\"runId\":\"run_1\",\"nodeId\":\"node_1\",\"ordinal\":1,\"type\":\"user_message\",\"status\":\"completed\",\"messageId\":\"msg_u1\"}'), \
             ('ti_2', 't_active', 'run_1', 'node_1', 'pt_1', 'pturn_1', NULL, 2, 'assistant_message', 'completed', '2026-10-01T10:03:00Z', \
              '{\"id\":\"ti_2\",\"threadId\":\"t_active\",\"runId\":\"run_1\",\"nodeId\":\"node_1\",\"ordinal\":2,\"type\":\"assistant_message\",\"status\":\"completed\",\"messageId\":\"msg_a1\",\"subagentId\":\"sub_1\"}'), \
             ('ti_rb', 't_active', 'run_2_rb', 'node_1', 'pt_1', 'pturn_1', NULL, 3, 'assistant_message', 'completed', '2026-10-01T10:06:30Z', \
              '{\"id\":\"ti_rb\",\"threadId\":\"t_active\",\"runId\":\"run_2_rb\",\"nodeId\":\"node_1\",\"ordinal\":3,\"type\":\"assistant_message\",\"status\":\"completed\"}'), \
             ('ti_fork_1', 't_fork', 'run_fork_1', NULL, NULL, NULL, NULL, 1, 'user_message', 'completed', '2026-10-01T11:01:00Z', \
              '{\"id\":\"ti_fork_1\",\"threadId\":\"t_fork\",\"runId\":\"run_fork_1\",\"ordinal\":1,\"type\":\"user_message\",\"status\":\"completed\"}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_turn_item_positions (thread_id, turn_item_id, ordinal) VALUES \
             ('t_active', 'ti_1', 1), ('t_active', 'ti_2', 2), ('t_active', 'ti_rb', 3), ('t_fork', 'ti_fork_1', 1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_checkpoint_scopes \
             (scope_id, thread_id, run_id, node_id, parent_scope_id, provider_thread_id, kind, ordinal_within_parent, advances_app_run_count, created_at, payload_json) VALUES \
             ('cs_1', 't_active', 'run_1', 'node_1', NULL, 'pt_1', 'run', 1, 1, '2026-10-01T10:05:00Z', '{\"id\":\"cs_1\",\"kind\":\"run\"}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_checkpoints \
             (checkpoint_id, thread_id, scope_id, run_id, node_id, parent_checkpoint_id, ordinal_within_scope, app_run_ordinal, status, captured_at, payload_json) VALUES \
             ('cp_1', 't_active', 'cs_1', 'run_1', 'node_1', NULL, 1, 1, 'captured', '2026-10-01T10:05:00Z', '{\"id\":\"cp_1\",\"status\":\"captured\"}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_context_handoffs \
             (context_handoff_id, thread_id, target_run_id, to_provider_thread_id, strategy, status, updated_at, payload_json) VALUES \
             ('ch_1', 't_active', 'run_1', 'pt_1', 'summary', 'completed', '2026-10-01T10:05:00Z', '{\"id\":\"ch_1\",\"strategy\":\"summary\"}')",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_context_transfers \
             (context_transfer_id, source_thread_id, target_thread_id, target_run_id, type, status, updated_at, payload_json) VALUES \
             ('ct_1', 't_active', 't_fork', 'run_fork_1', 'fork', 'completed', '2026-10-01T11:00:00Z', '{\"id\":\"ct_1\",\"sourceThreadId\":\"t_active\",\"targetThreadId\":\"t_fork\"}')",
            [],
        )?;
        Ok(())
    })?;
    Ok(())
}

#[tokio::test]
async fn hydrates_post_107_shell_16_table_thread_fork_http_routes_and_fts_search() -> TestResult {
    let dir = TempDir::new("sqlite")?;
    std::fs::create_dir_all(dir.0.join("userdata"))?;
    let sqlite = Arc::new(SqliteKernel::open(&dir.0.join("userdata/statev2.sqlite"))?);
    seed_post_107_db(&sqlite)?;
    let store = ShellStore::new(Arc::clone(&sqlite), dir.0.clone());

    // 1. Active ShellSnapshot (schemaVersion=2, sequence=500, active threads only, archivedThreads=[])
    let shell = store.shell_snapshot()?;
    assert_eq!(shell["schemaVersion"], 2);
    assert_eq!(shell["snapshotSequence"], 500);
    let projects = shell["projects"].as_array().ok_or("projects array")?;
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[0]["id"], "p_alpha");
    assert_eq!(projects[0]["projectIcon"]["value"], "🚀");
    assert_eq!(projects[0]["hasCustomTitle"], true);
    assert_eq!(projects[1]["id"], "p_beta");
    assert_eq!(projects[1]["archivedAt"], "2026-10-02T00:00:00Z");
    assert_eq!(shell["archivedThreads"], json!([]));
    let threads = shell["threads"].as_array().ok_or("threads array")?;
    assert_eq!(threads.len(), 2);
    let active = threads
        .iter()
        .find(|t| t["id"] == "t_active")
        .ok_or("t_active missing")?;
    assert_eq!(active["branch"], "fix/hydration");
    assert_eq!(active["worktreePath"], "/ws/alpha-wt");
    assert_eq!(active["pinnedAt"], "2026-10-01T10:10:00Z");
    assert_eq!(active["snoozedUntil"], "2026-10-05T00:00:00Z");
    assert_eq!(active["tags"], json!(["hotfix", "backend"]));
    assert_eq!(active["linkedPullRequest"]["number"], 42);
    assert_eq!(active["hasActionableProposedPlan"], true);
    assert_eq!(active["pendingRuntimeRequest"]["id"], "req_1");
    assert_eq!(active["itemCount"], 3);
    assert_eq!(active["latestUserMessageAt"], "2026-10-01T10:01:00Z");
    assert_eq!(active["latestVisibleMessage"]["id"], "msg_a1");

    // 2. Archived ShellSnapshot
    let archived = store.archived_shell_snapshot()?;
    assert_eq!(archived["schemaVersion"], 2);
    assert_eq!(archived["threads"].as_array().map(Vec::len), Some(1));
    assert_eq!(archived["threads"][0]["id"], "t_archived");
    assert_eq!(archived["threads"][0]["settledOverride"], "settled");

    // 3. Full 16-table ThreadProjection + rollback filtering + fork ancestor splicing
    let proj = store.thread_projection("t_active")?;
    for key in [
        "runs", "attempts", "nodes", "subagents", "providerSessions", "providerThreads",
        "providerTurns", "runtimeRequests", "messages", "plans", "turnItems",
        "checkpointScopes", "checkpoints", "contextHandoffs", "contextTransfers",
    ] {
        assert!(
            proj[key].as_array().is_some_and(|a| !a.is_empty()),
            "expected non-empty `{key}` in thread projection"
        );
    }
    // `ti_rb` belongs to rolled_back `run_2_rb` and must be filtered from `visibleTurnItems`
    let vis = proj["visibleTurnItems"].as_array().ok_or("visibleTurnItems")?;
    assert_eq!(vis.len(), 2);
    assert_eq!(vis[0]["sourceItemId"], "ti_1");
    assert_eq!(vis[1]["sourceItemId"], "ti_2");

    // Forked thread splices inherited ancestor items + synthetic fork marker + local item
    let fork_proj = store.thread_projection("t_fork")?;
    let fork_vis = fork_proj["visibleTurnItems"].as_array().ok_or("fork visible")?;
    assert_eq!(fork_vis.len(), 4);
    assert_eq!(fork_vis[0]["visibility"], "inherited");
    assert_eq!(fork_vis[2]["visibility"], "synthetic");
    assert_eq!(fork_vis[2]["item"]["type"], "fork");
    assert_eq!(fork_vis[3]["visibility"], "local");
    assert_eq!(fork_vis[3]["sourceItemId"], "ti_fork_1");

    // 4. getTurnItem & FTS + title searchThreads
    let ti = store.turn_item("t_active", "ti_2")?;
    assert_eq!(ti["item"]["id"], "ti_2");
    let fts = store.search_threads(&json!({ "query": "quantum widgets" }))?;
    assert_eq!(fts["matches"][0]["threadId"], "t_active");
    assert_eq!(fts["matches"][0]["snippet"], "Please hydrate historical quantum widgets");
    let metadata = store.search_threads(&json!({"query":"msg_u1"}))?;
    assert_eq!(metadata["matches"], json!([]));
    let by_title = store.search_threads(&json!({ "query": "Forked Investigation", "titlesOnly": true }))?;
    assert_eq!(by_title["matches"][0]["threadId"], "t_fork");

    // 5. HTTP routes: /bounded, /history, /transcript, 404 on deleted/missing, 400 on bad cursor
    let secrets = Arc::new(ServerSecretStore::new(dir.0.join("userdata/secrets"))?);
    let cookie = scoped_cookie_name(18111, Some("env-hyd"));
    let auth = Arc::new(AuthService::new(Arc::clone(&sqlite), secrets, cookie.clone(), None, None)?);
    let scopes: Vec<String> = AUTH_ADMIN_CLIENT_SCOPES.iter().map(|s| (*s).to_owned()).collect();
    let (token, _) = auth.issue_session("user", scopes, "bearer-access-token", None, false, unix_now_secs())?;
    let disp = Arc::new(LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: String::from("env-hyd"),
            home_dir: dir.0.clone(),
            cwd: dir.0.display().to_string(),
            server_mode: ServerMode::Desktop,
            bind_host: String::from("127.0.0.1"),
            cookie_name: cookie,
        },
        Arc::clone(&sqlite),
        PtySessionPool::default(),
    ));
    let state = Arc::new(GatewayState {
        environment_id: String::from("env-hyd"),
        server_port: 18111,
        origin_guard: Arc::new(RwLock::new(OriginGuardConfig::default())),
        auth: Arc::clone(&auth),
        ws_rpc: Arc::new(WsRpcHub::new(Arc::clone(&auth), disp)),
        ws_voice: Arc::new(VoiceWsState { auth: Arc::clone(&auth), backend: Arc::new(DefaultVoiceStreamBackend::default()) }),
        device_hub: Arc::new(DeviceHubProxy::new(Arc::clone(&auth), None)),
        mobile_files: Arc::new(MobileFilesService::new(MobileFilesConfig::default())),
        tailscale: Arc::new(TailscaleController::system()),
        mcp_oauth: Arc::new(McpOAuthEngine::generate_random(true)),
        mcp_router: None,
        desktop_mobile_token: None,
        desktop_readiness_secret: None,
        mobile_enabled: Arc::new(RwLock::new(false)),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, GatewayRouter::build(state).into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    let http = reqwest::Client::new();
    let log_id = shell["eventLogId"].as_str().ok_or("missing shell identity")?;
    for suffix in ["", "&eventLogId=another-history"] {
        let answer: Value = http.get(format!("http://{addr}/api/orchestration/shell?omitIdleSubagents=1&resumeFrom=500{suffix}"))
            .header("Authorization", format!("Bearer {token}")).send().await?.json().await?;
        assert_eq!(answer["snapshotSequence"], 500);
        assert_eq!(answer["eventLogId"], log_id);
        assert!(answer["resumable"].is_null());
    }
    for cursor in [499, 500, 501] {
        let answer: Value = http.get(format!("http://{addr}/api/orchestration/shell?omitIdleSubagents=1&resumeFrom={cursor}&eventLogId={log_id}"))
            .header("Authorization", format!("Bearer {token}")).send().await?.json().await?;
        if cursor == 500 {
            assert_eq!(answer, json!({"resumable":true}));
        } else {
            assert_eq!(answer["snapshotSequence"], 500);
        }
    }
    let bounded: Value = http.get(format!("http://{addr}/api/orchestration/threads/t_active/bounded"))
        .header("Authorization", format!("Bearer {token}")).send().await?.json().await?;
    assert_eq!(bounded["snapshotSequence"], 500);
    assert_eq!(bounded["hasMoreHistory"], false);
    assert_eq!(bounded["latestLocalTurnOrdinal"], 3);
    assert_eq!(bounded["projection"]["visibleTurnItems"].as_array().map(Vec::len), Some(2));
    let hist: Value = http.get(format!("http://{addr}/api/orchestration/threads/t_active/history"))
        .header("Authorization", format!("Bearer {token}")).send().await?.json().await?;
    assert_eq!(hist["items"].as_array().map(Vec::len), Some(2));
    assert_eq!(hist["subagents"][0]["id"], "sub_1");
    let transcript: Value = http.get(format!("http://{addr}/api/orchestration/threads/t_active/transcript"))
        .header("Authorization", format!("Bearer {token}")).send().await?.json().await?;
    assert_eq!(transcript["threadId"], "t_active");
    assert_eq!(transcript["title"], "Investigate SQLite Hydration");
    assert_eq!(transcript["items"].as_array().map(Vec::len), Some(2));
    let bad_cursor = http.get(format!("http://{addr}/api/orchestration/threads/t_active/history?cursor=not_valid_base64!!!"))
        .header("Authorization", format!("Bearer {token}")).send().await?;
    assert_eq!(bad_cursor.status(), 400);
    let missing = http.get(format!("http://{addr}/api/orchestration/threads/t_deleted/bounded"))
        .header("Authorization", format!("Bearer {token}")).send().await?;
    assert_eq!(missing.status(), 404);
    Ok(())
}

fn seed_settings_and_caches(home_dir: &Path) -> TestResult {
    let userdata = home_dir.join("userdata");
    let secrets_dir = userdata.join("secrets");
    let caches_dir = home_dir.join("caches");
    std::fs::create_dir_all(&secrets_dir)?;
    std::fs::create_dir_all(&caches_dir)?;
    let agy_dir = userdata
        .join("providers")
        .join("antigravity")
        .join(sha256_hex("antigravity"))
        .join("antigravity-acp");
    std::fs::create_dir_all(&agy_dir)?;
    std::fs::write(agy_dir.join("state.json"), "{}")?;
    std::fs::create_dir_all(home_dir.join("tools").join("deepseek-harness"))?;
    std::fs::write(home_dir.join("tools/deepseek-harness/bin.txt"), "stub")?;
    std::fs::create_dir_all(home_dir.join("tools").join("qwen-code"))?;
    std::fs::write(home_dir.join("tools/qwen-code/bin.txt"), "stub")?;
    let codex_id = "codex_e1af9b9a-b918-4724-afd0-54832a47d68b";
    let shadow_dir = userdata.join("providers").join("codex").join(codex_id).join("shadow");
    std::fs::create_dir_all(&shadow_dir)?;
    std::fs::write(shadow_dir.join("auth.json"), r#"{"tokens":{}}"#)?;
    let secrets = ServerSecretStore::new(&secrets_dir)?;
    secrets.set(&provider_auth_slot("codex-chatgpt", codex_id), b"oauth-json-placeholder")?;
    secrets.set(&provider_env_slot("deepseek_harness", "DEEPSEEK_API_KEY"), b"sk-ds-test")?;
    secrets.set(&provider_env_slot("qwen_code", "OPENAI_API_KEY"), b"sk-qwen-test")?;
    secrets.set(&text_generator_slot("custom", "apiKey", None), b"sk-tg-test")?;
    secrets.set(&usage_monitor_slot("deepseek"), b"sk-um-test")?;
    std::fs::write(
        caches_dir.join("antigravity.json"),
        json!({
            "installed": true,
            "version": "1.5.2",
            "auth": { "status": "authenticated", "label": "OAuth" },
            "models": [{ "slug": "gemini-4-neon", "name": "Gemini 4 Neon", "isCustom": false, "capabilities": null }]
        })
        .to_string(),
    )?;
    std::fs::write(
        caches_dir.join(format!("{codex_id}.json")),
        json!({
            "installed": true,
            "version": "0.19.0",
            "models": [{ "slug": "gpt-6-luna", "name": "GPT-6 Luna", "isCustom": false, "capabilities": null }]
        })
        .to_string(),
    )?;
    let presets: Vec<Value> = (1..=5)
        .map(|i| json!({ "id": format!("preset_{i}"), "name": format!("Preset {i}"), "readOnly": i == 1 }))
        .collect();
    let settings = json!({
        "agentPresets": presets,
        "unknownFutureField": { "keep": true },
        "providerInstances": {
            "antigravity": { "driver": "antigravity", "displayName": "Antigravity Pro", "enabled": true },
            "claudeAgent": { "driver": "claudeAgent", "enabled": true },
            "deepseek_harness": {
                "driver": "acpRegistry",
                "displayName": "DeepSeek Harness",
                "enabled": true,
                "environment": [{ "name": "DEEPSEEK_API_KEY", "value": "", "sensitive": true, "valueRedacted": true }]
            },
            "qwen_code": {
                "driver": "acpRegistry",
                "displayName": "Qwen Code",
                "enabled": true,
                "environment": [{ "name": "OPENAI_API_KEY", "value": "", "sensitive": true, "valueRedacted": true }]
            },
            "codex_e1af9b9a-b918-4724-afd0-54832a47d68b": { "driver": "codex", "displayName": "Codex Work", "enabled": true },
            "codex": { "driver": "codex", "enabled": true }
        },
        "textGenerators": { "custom": { "apiKey": SECRET_REDACTED } },
        "usageMonitoring": { "api": { "deepseek": { "apiKey": SECRET_REDACTED } } }
    });
    std::fs::write(userdata.join("settings.json"), serde_json::to_string_pretty(&settings)?)?;
    std::fs::write(
        userdata.join("keybindings.json"),
        serde_json::to_string_pretty(&json!([
            { "key": "mod+k", "command": "commandPalette.toggle", "when": "!terminalFocus" },
            { "key": "mod+shift+m", "command": "modelPicker.toggle" }
        ]))?,
    )?;
    Ok(())
}

#[test]
fn hydrates_five_presets_six_providers_secrets_redaction_caches_and_keybindings() -> TestResult {
    let dir = TempDir::new("settings")?;
    seed_settings_and_caches(&dir.0)?;
    let store = SettingsStore::open(&dir.0);
    let snap = store.snapshot();
    assert_eq!(snap["agentPresets"].as_array().map(Vec::len), Some(5));
    assert_eq!(snap["unknownFutureField"]["keep"], true);
    assert_eq!(snap["textGenerators"]["custom"]["apiKey"], SECRET_REDACTED);
    assert_eq!(snap["usageMonitoring"]["api"]["deepseek"], false);
    assert_eq!(snap["providerInstances"]["deepseek_harness"]["environment"][0]["valueRedacted"], true);

    // Updating settings with redacted markers MUST NOT overwrite existing `.bin` secrets!
    let updated = store.apply_patch(&json!({
        "defaultAutoPull": true,
        "textGenerators": { "custom": { "apiKey": SECRET_REDACTED } },
        "providerInstances": snap["providerInstances"],
    }))?;
    assert_eq!(updated["defaultAutoPull"], true);
    let secrets = ServerSecretStore::new(dir.0.join("userdata/secrets"))?;
    assert_eq!(
        secrets.get(&usage_monitor_slot("deepseek"))?.map(|s| s.expose_secret().to_vec()),
        Some(b"sk-um-test".to_vec())
    );
    assert_eq!(
        secrets.get(&provider_env_slot("deepseek_harness", "DEEPSEEK_API_KEY"))?.map(|s| s.expose_secret().to_vec()),
        Some(b"sk-ds-test".to_vec())
    );
    assert_eq!(
        secrets.get(&text_generator_slot("custom", "apiKey", None))?.map(|s| s.expose_secret().to_vec()),
        Some(b"sk-tg-test".to_vec())
    );

    // Dynamic provider hydration reflects all 6 configured instances + cached models + real auth status
    let providers = build_providers_snapshot_for_home(&dir.0, &updated);
    let find_p = |id: &str| providers.iter().find(|p| p["instanceId"] == id).cloned();
    let agy = find_p("antigravity").ok_or("antigravity missing")?;
    assert_eq!(agy["displayName"], "Antigravity Pro");
    assert_eq!(agy["installed"], true);
    assert_eq!(agy["auth"]["status"], "authenticated");
    assert_eq!(agy["version"], "1.5.2");
    assert_eq!(agy["models"][0]["slug"], "gemini-4-neon");
    let codex_2 = find_p("codex_e1af9b9a-b918-4724-afd0-54832a47d68b").ok_or("codex_2 missing")?;
    assert_eq!(codex_2["displayName"], "Codex Work");
    assert_eq!(codex_2["auth"]["status"], "authenticated");
    assert_eq!(codex_2["models"][0]["slug"], "gpt-6-luna");
    let ds = find_p("deepseek_harness").ok_or("deepseek missing")?;
    assert_eq!(ds["installed"], true);
    assert_eq!(ds["auth"]["status"], "authenticated");
    let qwen = find_p("qwen_code").ok_or("qwen missing")?;
    assert_eq!(qwen["installed"], true);
    assert_eq!(qwen["auth"]["status"], "authenticated");

    // Keybindings load, compile AST, upsert, and remove
    let kb0 = load_keybindings_snapshot(&dir.0);
    assert_eq!(kb0.keybindings.len(), 2);
    assert!(kb0.issues.is_empty());
    assert_eq!(kb0.keybindings[0]["shortcut"]["modKey"], true);
    assert_eq!(kb0.keybindings[0]["whenAst"]["type"], "not");
    let kb1 = upsert_keybinding_file(&dir.0, &json!({ "key": "mod+b", "command": "sidebar.toggle" }))?;
    assert_eq!(kb1.keybindings.len(), 3);
    let kb2 = remove_keybinding_file(&dir.0, &json!({ "key": "mod+b", "command": "sidebar.toggle" }))?;
    assert_eq!(kb2.keybindings.len(), 2);
    Ok(())
}
