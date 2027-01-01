//! Stress-test scratch and worktree lifecycle with large projections
//! Use the test runner’s isolated temporary directory on every platform

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use coop_orchestrator::MAX_DETAIL_STRING_BYTES;
use coop_server_gateway::auth::{AuthenticatedSession, random_hex};
use coop_server_gateway::auth_schema::AUTH_ADMIN_CLIENT_SCOPES;
use coop_server_gateway::origin_guard::ServerMode;
use coop_server_gateway::projection_sql_history::{
    BoundedQuery, HistoryQuery, load_bounded_thread_snapshot, load_thread_history_page,
};
use coop_server_gateway::ws_rpc_shell_store::ShellStore;
use coop_server_gateway::{GatewayError, LiveWsRpcConfig, LiveWsRpcDispatcher, WsRpcDispatcher, WsRpcOutcome};
use coop_server_runtime::coop_pty::PtySessionPool;
use coop_sqlite::SqliteKernel;
use rusqlite::Connection;
use serde_json::{Value, json};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
struct SandboxDir(PathBuf);

impl SandboxDir {
    fn new(tag: &str) -> TestResult<Self> {
        Self::new_in(std::env::temp_dir(), tag)
    }

    fn scratch(tag: &str) -> TestResult<Self> {
        let base = std::env::var_os("COOP_TEST_SCRATCH_ROOT")
            .filter(|path| !path.is_empty())
            .map_or_else(std::env::temp_dir, PathBuf::from);
        Self::new_in(base, tag)
    }

    fn new_in(base: PathBuf, tag: &str) -> TestResult<Self> {
        let dir = base.join(format!("{tag}-{}", random_hex(8)));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for SandboxDir {
    fn drop(&mut self) {
        let _ = coop_server_runtime::coop_sandbox::unlink_internal_links(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn session_with_scopes(scopes: &[&str]) -> AuthenticatedSession {
    AuthenticatedSession {
        session_id: format!("sess_{}", random_hex(6)), subject: "desktop-stress".into(),
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(), method: "bearer-access-token".into(),
        jkt: None, is_mobile_access: false, is_mcp_client: false, expires_at: i64::MAX, renewable: false,
    }
}

fn admin_session() -> AuthenticatedSession { session_with_scopes(AUTH_ADMIN_CLIENT_SCOPES) }

fn open_dispatcher(home: &Path, sqlite: Arc<SqliteKernel>) -> Arc<LiveWsRpcDispatcher> {
    Arc::new(LiveWsRpcDispatcher::new(
        LiveWsRpcConfig {
            environment_id: format!("env_stress_{}", random_hex(4)), home_dir: home.to_path_buf(),
            cwd: home.display().to_string(), server_mode: ServerMode::Desktop,
            bind_host: "127.0.0.1".into(), cookie_name: "coop_stress".into(),
        },
        sqlite, PtySessionPool::default(),
    ))
}

async fn rpc_unary(d: &LiveWsRpcDispatcher, m: &str, p: Value, s: &AuthenticatedSession) -> Result<Value, GatewayError> {
    match d.dispatch(m, p, s).await? {
        WsRpcOutcome::Unary(v) => Ok(v),
        WsRpcOutcome::UnaryVoid => Ok(Value::Null),
        _ => Err(GatewayError::Internal { reason: format!("expected unary for {m}") }),
    }
}

async fn rpc_stream_first(d: &LiveWsRpcDispatcher, m: &str, p: Value, s: &AuthenticatedSession) -> Result<Value, GatewayError> {
    match d.dispatch(m, p, s).await? {
        WsRpcOutcome::LiveStream { mut initial_chunks, .. } if !initial_chunks.is_empty() => Ok(initial_chunks.remove(0)),
        _ => Err(GatewayError::Internal { reason: format!("expected stream for {m}") }),
    }
}

fn git(dir: &Path, args: &[&str]) -> TestResult {
    let out = Command::new("git").current_dir(dir).args(args)
        .env("GIT_AUTHOR_NAME", "Stress").env("GIT_AUTHOR_EMAIL", "stress@example.invalid")
        .env("GIT_COMMITTER_NAME", "Stress").env("GIT_COMMITTER_EMAIL", "stress@example.invalid")
        .output()?;
    if !out.status.success() {
        return Err(format!("git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(())
}

fn create_dir_link(link: &Path, target: &Path) -> TestResult {
    #[cfg(windows)]
    {
        let out = Command::new("cmd.exe").args(["/D", "/C", "mklink", "/J"]).arg(link).arg(target).output()?;
        if !out.status.success() {
            return Err(format!("mklink /J failed: {}", String::from_utf8_lossy(&out.stderr)).into());
        }
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link)?;
    Ok(())
}

async fn probe_registered_checkout(shell: &ShellStore, tid: &str, expect_registered: bool) -> TestResult {
    let mut events = shell.subscribe_thread(tid);
    shell.dispatch_command(&json!({
        "type": "message.dispatch", "commandId": format!("probe-chk-{}", random_hex(8)),
        "threadId": tid, "messageId": format!("msg-chk-{}", random_hex(8)),
        "text": "checkout probe", "attachments": [],
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "dispatchMode": { "type": "start_immediately" }
    }))?;
    let proj = shell.thread_projection(tid)?;
    let run = proj["runs"].as_array().ok_or("runs")?.last().ok_or("last run")?;
    let id = run["id"].as_str().ok_or("missing run id")?;
    // Dispatch commits admission before the worker can validate the checkout.
    if run["status"] != "failed" {
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let ev = &events.recv().await?.event;
                if ev.event_type == "run.updated" && ev.payload["id"] == id && ev.payload["status"] == "failed" {
                    return TestResult::Ok(());
                }
            }
        }).await??;
    }
    let settled = shell.thread_projection(tid)?;
    let failed = settled["runs"].as_array().ok_or("runs")?.last().ok_or("last run")?;
    assert_eq!(failed["id"], id);
    assert_eq!(failed["status"], "failed");
    let msg = failed["failure"]["message"].as_str().ok_or("missing failure message")?;
    if expect_registered {
        assert_ne!(msg, "Provider cannot start: unregistered checkout", "thread {tid} rejected");
    } else {
        assert_eq!(msg, "Provider cannot start: unregistered checkout", "thread {tid} not rejected");
    }
    Ok(())
}

fn assert_indexed_plan(conn: &Connection, label: &str, sql: &str, params: &[&dyn rusqlite::ToSql], expected_index: &str) -> TestResult {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let mut rows = stmt.query(params)?;
    let mut lines = Vec::new();
    while let Some(r) = rows.next()? { lines.push(r.get::<_, String>(3)?); }
    let joined = lines.join(" | ");
    for line in &lines {
        if line.starts_with("SCAN ")
            && !line.contains("USING INDEX") && !line.contains("USING COVERING INDEX")
            && !line.contains("VIRTUAL TABLE") && !line.contains("CONSTANT") && !line.contains("SUBQUERY")
        {
            panic!("[{label}] full table SCAN detected: {joined}");
        }
    }
    assert!(lines.iter().any(|l| l.contains(expected_index)), "[{label}] expected `{expected_index}` in: {joined}");
    println!("[EQP][{label}] OK -> {joined}");
    Ok(())
}

fn seed_2200_threads_db(db: &SqliteKernel) -> TestResult {
    let (big_64k, big_48k, big_32k) = ("x".repeat(65_536), "r".repeat(49_152), "d".repeat(32_768));
    db.submit_write(move |tx| {
        tx.execute_batch(
            "INSERT INTO projection_projects(project_id,title,workspace_root,scripts_json,created_at,updated_at) VALUES
             ('p0','Alpha','/sandbox/p0','[]','2026-01-01T00:00:00Z','2026-12-20T00:00:00Z'),
             ('p1','Beta','/sandbox/p1','[]','2026-01-01T00:00:00Z','2026-12-20T00:00:00Z'),
             ('p2','Gamma','/sandbox/p2','[]','2026-01-01T00:00:00Z','2026-12-20T00:00:00Z'),
             ('p3','Delta','/sandbox/p3','[]','2026-01-01T00:00:00Z','2026-12-20T00:00:00Z');
             WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<2200)
             INSERT INTO orchestration_v2_projection_threads(thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,archived_at,payload_json,provider_instance_id)
             SELECT CASE WHEN n=1 THEN 'thr_mega_10k' ELSE printf('thr_%04d',n) END,'p'||(n%4),CASE WHEN n=1 THEN 'Mega 10k Session' ELSE 'Session '||n END,'codex','full-access','default','2025-01-01T00:00:00Z',
               CASE WHEN n BETWEEN 802 AND 1401 THEN '2025-01-01T00:00:00Z' WHEN n BETWEEN 1402 AND 1801 THEN '2026-06-01T00:00:00Z' ELSE printf('2026-12-20T00:%02d:%02dZ',(n/60)%60,n%60) END,
               CASE WHEN n BETWEEN 1402 AND 1801 THEN '2026-06-01T00:00:00Z' ELSE NULL END,
               CASE WHEN n BETWEEN 802 AND 1401 THEN json_object('lineage',json_object('parentThreadId',NULL,'relationshipToParent',NULL,'rootThreadId',printf('thr_%04d',n)),'settledOverride','settled','settledAt','2025-01-01T00:00:00Z')
                    WHEN n BETWEEN 1802 AND 2200 THEN json_object('lineage',json_object('parentThreadId','thr_0002','relationshipToParent','subagent','rootThreadId','thr_0002'))
                    ELSE json_object('lineage',json_object('parentThreadId',NULL,'relationshipToParent',NULL,'rootThreadId',CASE WHEN n=1 THEN 'thr_mega_10k' ELSE printf('thr_%04d',n) END)) END,'codex' FROM ids;
             WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<2200)
             INSERT INTO orchestration_v2_projection_thread_item_counts(thread_id,item_count) SELECT CASE WHEN n=1 THEN 'thr_mega_10k' ELSE printf('thr_%04d',n) END, CASE WHEN n=1 THEN 10000 ELSE 20 END FROM ids;
             WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<2200)
             INSERT INTO orchestration_v2_projection_runs(run_id,thread_id,ordinal,provider,provider_thread_id,status,requested_at,completed_at,payload_json,provider_instance_id)
             SELECT 'run_'||n,CASE WHEN n=1 THEN 'thr_mega_10k' ELSE printf('thr_%04d',n) END,1,'codex','pt_'||n,CASE WHEN n=1802 THEN 'running' ELSE 'completed' END,'2026-12-20T00:00:00Z',CASE WHEN n=1802 THEN NULL ELSE '2026-12-20T00:01:00Z' END,json_object('id','run_'||n,'ordinal',1,'status',CASE WHEN n=1802 THEN 'running' ELSE 'completed' END,'startedAt','2026-12-20T00:00:01Z'),'codex' FROM ids;
             WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<2200), k(m) AS (SELECT 1 UNION ALL SELECT m+1 FROM k WHERE m<20)
             INSERT INTO orchestration_v2_projection_messages(message_id,thread_id,run_id,role,streaming,created_at,updated_at,payload_json,search_text)
             SELECT 'msg_'||n||'_'||m,CASE WHEN n=1 THEN 'thr_mega_10k' ELSE printf('thr_%04d',n) END,'run_'||n,CASE WHEN m%2=1 THEN 'user' ELSE 'assistant' END,CASE WHEN n=1 AND m=20 THEN 1 ELSE 0 END,printf('2026-12-20T00:00:%02dZ',m),printf('2026-12-20T00:00:%02dZ',m),json_object('id','msg_'||n||'_'||m,'role',CASE WHEN m%2=1 THEN 'user' ELSE 'assistant' END,'text',CASE WHEN n=2 AND m=1 THEN 'stressneedle marigold' ELSE 'msg body '||n||'_'||m END),CASE WHEN n=2 AND m=1 THEN 'stressneedle marigold' ELSE 'msg body '||n||'_'||m END FROM ids CROSS JOIN k;
             WITH RECURSIVE ids(n) AS (SELECT 2 UNION ALL SELECT n+1 FROM ids WHERE n<2200), k(m) AS (SELECT 1 UNION ALL SELECT m+1 FROM k WHERE m<20)
             INSERT INTO orchestration_v2_projection_turn_items(turn_item_id,thread_id,run_id,ordinal,type,status,updated_at,payload_json)
             SELECT 'ti_'||n||'_'||m,printf('thr_%04d',n),'run_'||n,m,CASE WHEN m%2=1 THEN 'user_message' ELSE 'assistant_message' END,'completed','2026-12-20T00:00:00Z',json_object('id','ti_'||n||'_'||m,'threadId',printf('thr_%04d',n),'runId','run_'||n,'ordinal',m,'type',CASE WHEN m%2=1 THEN 'user_message' ELSE 'assistant_message' END,'text','item '||m) FROM ids CROSS JOIN k;
             WITH RECURSIVE mega(m) AS (SELECT 1 UNION ALL SELECT m+1 FROM mega WHERE m<9995)
             INSERT INTO orchestration_v2_projection_turn_items(turn_item_id,thread_id,run_id,provider_turn_id,ordinal,type,status,updated_at,payload_json)
             SELECT 'mega_'||m,'thr_mega_10k','run_1','pturn_mega_'||((m%50)+1),m,CASE WHEN m%20=1 THEN 'user_message' ELSE 'assistant_message' END,'completed','2026-12-20T00:00:00Z',json_object('id','mega_'||m,'threadId','thr_mega_10k','runId','run_1','ordinal',m,'type',CASE WHEN m%20=1 THEN 'user_message' ELSE 'assistant_message' END,'text','mega turn '||m) FROM mega;
             WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM r WHERE n<200) INSERT INTO orchestration_v2_projection_runtime_requests(runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json) SELECT 'req_'||n,printf('thr_%04d',n+1),'node_'||n,'approval','pending','2026-12-20T00:05:00Z',json_object('id','req_'||n) FROM r;
             WITH RECURSIVE p(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM p WHERE n<100) INSERT INTO orchestration_v2_projection_plans(plan_id,thread_id,run_id,node_id,kind,status,payload_json) SELECT 'plan_'||n,printf('thr_%04d',n+1),'run_'||(n+1),'node_'||n,'proposed_plan','active',json_object('id','plan_'||n) FROM p;
             WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<2200) INSERT INTO orchestration_v2_projection_provider_threads(provider_thread_id,thread_id,owner_node_id,provider,provider_session_id,status,first_run_ordinal,updated_at,payload_json,provider_instance_id) SELECT 'pt_'||n,CASE WHEN n=1 THEN 'thr_mega_10k' ELSE printf('thr_%04d',n) END,NULL,'codex','ps_'||n,'ready',1,'2026-12-20T00:00:00Z','{}','codex' FROM ids;
             WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<2200) INSERT INTO orchestration_v2_projection_provider_sessions(provider_session_id,thread_id,provider,status,updated_at,payload_json,provider_instance_id) SELECT 'ps_'||n,CASE WHEN n=1 THEN 'thr_mega_10k' ELSE printf('thr_%04d',n) END,'codex','ready','2026-12-20T00:00:00Z','{}','codex' FROM ids;
             WITH RECURSIVE pt(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM pt WHERE n<50) INSERT INTO orchestration_v2_projection_provider_turns(provider_turn_id,thread_id,provider_thread_id,node_id,ordinal,status,payload_json) SELECT 'pturn_mega_'||n,'thr_mega_10k','pt_1','node_mega_'||n,n,'completed',json_object('id','pturn_mega_'||n,'turnTokenUsage',json_object('inputTokens',100,'cachedInputTokens',20,'outputTokens',30,'outputDurationMs',15)) FROM pt;
             WITH RECURSIVE s(n) AS (SELECT 1802 UNION ALL SELECT n+1 FROM s WHERE n<2200) INSERT INTO orchestration_v2_projection_subagents(subagent_id,thread_id,run_id,parent_node_id,provider,child_thread_id,origin,status,started_at,updated_at,payload_json) SELECT 'sub_'||n,'thr_0002','run_2','node_parent','codex',printf('thr_%04d',n),'app_owned','completed','2026-12-20T00:00:00Z','2026-12-20T00:01:00Z',json_object('id','sub_'||n) FROM s;
             WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM c WHERE n<100) INSERT INTO orchestration_v2_projection_checkpoints(checkpoint_id,thread_id,scope_id,run_id,node_id,ordinal_within_scope,status,captured_at,payload_json) SELECT 'cp_'||n,'thr_mega_10k','scope_1','run_1','node_1',n,'completed','2026-12-20T00:00:00Z',json_object('id','cp_'||n) FROM c;
             INSERT INTO ballast VALUES(zeroblob(2097152)); DELETE FROM ballast;",
        )?;
        for (ord, ty, payload) in [
            (9996, "command_execution", json!({"id":"mega_9996","threadId":"thr_mega_10k","runId":"run_1","ordinal":9996,"type":"command_execution","status":"completed","output":big_64k})),
            (9997, "file_change", json!({"id":"mega_9997","threadId":"thr_mega_10k","runId":"run_1","ordinal":9997,"type":"file_change","status":"completed","diffStr":big_64k,"oldStr":big_32k,"newStr":big_32k})),
            (9998, "dynamic_tool", json!({"id":"mega_9998","threadId":"thr_mega_10k","runId":"run_1","ordinal":9998,"type":"dynamic_tool","status":"completed","input":big_32k,"output":big_32k})),
            (9999, "subagent", json!({"id":"mega_9999","threadId":"thr_mega_10k","runId":"run_1","ordinal":9999,"type":"subagent","status":"completed","result":big_48k})),
            (10000, "assistant_message", json!({"id":"mega_10000","threadId":"thr_mega_10k","runId":"run_1","ordinal":10000,"type":"assistant_message","status":"completed","text":"final mega reply"})),
        ] {
            tx.execute("INSERT INTO orchestration_v2_projection_turn_items(turn_item_id,thread_id,run_id,provider_turn_id,ordinal,type,status,updated_at,payload_json) VALUES (?1,'thr_mega_10k','run_1','pturn_mega_50',?2,?3,'completed','2026-12-20T00:10:00Z',?4)", (format!("mega_{ord}"), ord, ty, payload.to_string()))?;
        }
        Ok(())
    })?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scale_2200_threads_cold_start_paging_indexes_and_concurrent_vacuum() -> TestResult {
    let sandbox = SandboxDir::new("scale-2k")?;
    let home = sandbox.0.join("home");
    fs::create_dir_all(home.join("userdata"))?;
    let db_path = home.join("userdata/statev2.sqlite");
    Connection::open(&db_path)?.execute_batch("PRAGMA auto_vacuum=NONE; CREATE TABLE ballast(x BLOB);")?;
    let seed_t0 = Instant::now();
    {
        let seed_db = SqliteKernel::open(&db_path)?;
        seed_2200_threads_db(&seed_db)?;
        seed_db.shutdown()?;
    }
    let seed_ms = seed_t0.elapsed().as_secs_f64() * 1000.0;

    let open_t0 = Instant::now();
    let sqlite = Arc::new(SqliteKernel::open(&db_path)?);
    let cold_open_ms = open_t0.elapsed().as_secs_f64() * 1000.0;
    let dispatcher = open_dispatcher(&home, Arc::clone(&sqlite));
    let admin = admin_session();

    let t0 = Instant::now();
    let filtered = rpc_stream_first(&dispatcher, "orchestration.subscribeShell", json!({"omitOlderSettled": true, "omitIdleSubagents": true}), &admin).await?;
    let shell_filtered_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(filtered["snapshot"]["threads"].as_array().map(Vec::len), Some(802));
    let omitted_total: u64 = filtered["snapshot"]["olderSettled"]["counts"].as_array().ok_or("counts")?.iter().filter_map(|c| c["count"].as_u64()).sum();
    assert_eq!(omitted_total, 600);

    let t0 = Instant::now();
    let full = rpc_stream_first(&dispatcher, "orchestration.subscribeShell", json!({"omitOlderSettled": false, "omitIdleSubagents": false}), &admin).await?;
    let shell_full_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(full["snapshot"]["threads"].as_array().map(Vec::len), Some(1800));

    let t0 = Instant::now();
    let archived = rpc_unary(&dispatcher, "orchestration.getArchivedShellSnapshot", json!({}), &admin).await?;
    let archived_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(archived["threads"].as_array().map(Vec::len), Some(400));

    let t0 = Instant::now();
    let bounded = load_bounded_thread_snapshot(&sqlite, "thr_mega_10k", 0, &BoundedQuery::default())?;
    let bounded_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(bounded["latestLocalTurnOrdinal"], 10_000);
    assert_eq!(bounded["hasMoreHistory"], true);
    let visible = bounded["projection"]["visibleTurnItems"].as_array().ok_or("visibleTurnItems")?;
    let by_id = |id: &str| visible.iter().find(|r| r["sourceItemId"] == id).map(|r| &r["item"]);
    let (cmd_it, fc_it, dyn_it, sub_it) = (by_id("mega_9996").ok_or("9996")?, by_id("mega_9997").ok_or("9997")?, by_id("mega_9998").ok_or("9998")?, by_id("mega_9999").ok_or("9999")?);
    assert!(cmd_it.get("output").is_none() && cmd_it["outputOmitted"] == true);
    assert!(fc_it.get("diffStr").is_none() && fc_it.get("oldStr").is_none() && fc_it.get("newStr").is_none());
    assert!(dyn_it.get("output").is_none() && dyn_it["outputOmitted"] == true && dyn_it["input"]["truncated"] == true);
    assert!(sub_it["result"].as_str().ok_or("sub result")?.len() <= MAX_DETAIL_STRING_BYTES + 128);

    let mut cursor = bounded["historyCursor"].as_str().ok_or("historyCursor")?.to_owned();
    let mut prev_min_pos = visible.first().and_then(|r| r["position"].as_u64()).ok_or("first pos")?;
    let mut seen_ids: HashSet<String> = visible.iter().filter_map(|r| r["sourceItemId"].as_str().map(str::to_owned)).collect();
    let mut page_times = Vec::with_capacity(5);
    for page_idx in 1..=5 {
        let pt0 = Instant::now();
        let page = load_thread_history_page(&sqlite, "thr_mega_10k", 0, &HistoryQuery { cursor: Some(cursor), ..Default::default() })?;
        page_times.push(pt0.elapsed().as_secs_f64() * 1000.0);
        let items = page["items"].as_array().ok_or("page items")?;
        assert!(!items.is_empty() && page["hasMoreHistory"] == true, "page {page_idx}");
        assert_eq!(items.last().and_then(|r| r["position"].as_u64()).ok_or("last pos")? + 1, prev_min_pos);
        for row in items { assert!(seen_ids.insert(row["sourceItemId"].as_str().ok_or("sid")?.to_owned())); }
        prev_min_pos = items.first().and_then(|r| r["position"].as_u64()).ok_or("min pos")?;
        cursor = page["nextCursor"].as_str().ok_or("nextCursor")?.to_owned();
    }

    let sample_ids = json!(["thr_mega_10k", "thr_0002", "thr_0003"]).to_string();
    let eqp_checks: [(&str, &str, &str, bool); 10] = [
        ("messages_shell_latest", "SELECT thread_id, message_id, role, updated_at, rowid FROM orchestration_v2_projection_messages WHERE thread_id IN (SELECT value FROM json_each(?1)) ORDER BY thread_id, updated_at DESC, created_at DESC, message_id DESC", "idx_v2_messages_shell_latest", true),
        ("messages_streaming", "SELECT payload_json, created_at, message_id FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND streaming=1", "idx_v2_messages_streaming", false),
        ("runtime_req_pending", "SELECT thread_id, runtime_request_id, kind, created_at, payload_json FROM orchestration_v2_projection_runtime_requests WHERE status='pending' AND thread_id IN (SELECT value FROM json_each(?1)) ORDER BY thread_id, created_at DESC, runtime_request_id DESC", "idx_v2_runtime_req_pending_order", true),
        ("plans_active_proposed", "SELECT DISTINCT thread_id FROM orchestration_v2_projection_plans WHERE kind='proposed_plan' AND status='active' AND thread_id IN (SELECT value FROM json_each(?1))", "idx_v2_plans_active_proposed", true),
        ("provider_threads_root", "SELECT thread_id, provider_thread_id FROM orchestration_v2_projection_provider_threads INDEXED BY idx_v2_provider_threads_root_order WHERE owner_node_id IS NULL AND thread_id IN (SELECT value FROM json_each(?1)) ORDER BY thread_id, COALESCE(first_run_ordinal, 0) ASC, provider_thread_id ASC", "idx_v2_provider_threads_root_order", true),
        ("provider_sessions_updated", "SELECT thread_id FROM orchestration_v2_projection_provider_sessions WHERE thread_id IN (SELECT value FROM json_each(?1)) ORDER BY thread_id, updated_at DESC, provider_session_id DESC", "idx_v2_provider_sessions_thread_updated", true),
        ("threads_archived_order", "SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL AND archived_at IS NOT NULL ORDER BY updated_at DESC", "idx_v2_threads_archived_updated", false),
        ("threads_active_shell", "SELECT thread_id FROM orchestration_v2_projection_threads WHERE deleted_at IS NULL AND archived_at IS NULL ORDER BY updated_at DESC", "orchestration_v2_projection_threads_active_shell_idx", false),
        ("history_window_seek", "SELECT rowid FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND (ordinal,turn_item_id) < (9000,'mega_9000') ORDER BY ordinal DESC, turn_item_id DESC LIMIT 75", "orchestration_v2_projection_turn_items_thread_ordinal_idx", false),
        ("turn_items_pturn_type", "SELECT 1 FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND provider_turn_id='pturn_mega_50' AND type IN ('command_execution','file_change')", "idx_v2_turn_items_thread_pturn_type", false),
    ];
    sqlite.read(|conn| {
        for (label, sql, expected, use_json) in &eqp_checks {
            let p: &[&dyn rusqlite::ToSql] = if *use_json { &[&sample_ids] } else if sql.contains("?1") { &[&"thr_mega_10k"] } else { &[] };
            assert_indexed_plan(conn, label, sql, p, expected).map_err(|e| coop_sqlite::SqliteError::WriteRejected { reason: e.to_string() })?;
        }
        Ok(())
    })?;

    let conc_t0 = Instant::now();
    let (d_vac, admin_vac) = (Arc::clone(&dispatcher), admin.clone());
    let vac_task = tokio::spawn(async move {
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            match rpc_unary(&d_vac, "server.reclaimDatabaseSpace", json!({}), &admin_vac).await {
                Ok(v) => return Ok::<(Value, u32), GatewayError>((v, attempts)),
                Err(GatewayError::ServiceUnavailable { .. }) if attempts < 50_000 => tokio::task::yield_now().await,
                Err(err) => return Err(err),
            }
        }
    });
    let mut read_tasks = Vec::with_capacity(32);
    for idx in 0..32usize {
        let (d, s) = (Arc::clone(&dispatcher), admin.clone());
        read_tasks.push(tokio::spawn(async move {
            match idx % 3 {
                0 => rpc_stream_first(&d, "orchestration.subscribeShell", json!({"omitOlderSettled": true, "omitIdleSubagents": true}), &s).await.map(|v| v["snapshot"]["threads"].as_array().map(Vec::len).unwrap_or(0)),
                1 => rpc_stream_first(&d, "orchestration.subscribeThread", json!({"threadId": "thr_mega_10k", "acceptBoundedSnapshot": true}), &s).await.map(|v| v["projection"]["visibleTurnItems"].as_array().map(Vec::len).unwrap_or(0)),
                _ => rpc_unary(&d, "orchestration.getArchivedShellSnapshot", json!({}), &s).await.map(|v| v["threads"].as_array().map(Vec::len).unwrap_or(0)),
            }
        }));
    }
    let (d_probe, s_probe) = (Arc::clone(&dispatcher), admin.clone());
    let probe_task = tokio::spawn(async move {
        let mut max_ms = 0.0f64;
        for _ in 0..16 {
            let pt = Instant::now();
            let _ = rpc_unary(&d_probe, "server.probe", json!({}), &s_probe).await?;
            max_ms = max_ms.max(pt.elapsed().as_secs_f64() * 1000.0);
            tokio::task::yield_now().await;
        }
        Ok::<f64, GatewayError>(max_ms)
    });
    let (vac_res, probe_res, read_results) = tokio::time::timeout(Duration::from_secs(60), async {
        let mut counts = Vec::with_capacity(32);
        for task in read_tasks { counts.push(task.await); }
        (vac_task.await, probe_task.await, counts)
    }).await?;
    let conc_ms = conc_t0.elapsed().as_secs_f64() * 1000.0;
    let (_, vac_attempts) = vac_res??;
    let max_probe_ms = probe_res??;
    for (idx, item) in read_results.into_iter().enumerate() { assert!(item?? > 0, "reader {idx} empty"); }
    sqlite.read(|conn| {
        assert_eq!(conn.query_row("PRAGMA auto_vacuum", [], |r| r.get::<_, u32>(0))?, 2);
        assert_eq!(conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?, "ok");
        Ok(())
    })?;
    let search = rpc_unary(&dispatcher, "orchestration.searchThreads", json!({"query": "stressneedle"}), &admin).await?;
    assert!(search["matches"].as_array().is_some_and(|m| m.iter().any(|x| x["threadId"] == "thr_0002")));
    println!("[METRICS][scale_2k] seed_ms={seed_ms:.2} cold_open_ms={cold_open_ms:.2} shell_filtered_ms={shell_filtered_ms:.2} shell_full_ms={shell_full_ms:.2} archived_ms={archived_ms:.2} bounded_ms={bounded_ms:.2} pages_ms={page_times:?} conc_vacuum_32reads_ms={conc_ms:.2} vac_attempts={vac_attempts} max_probe_ms={max_probe_ms:.2}");
    drop(dispatcher);
    sqlite.shutdown()?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scratch_uuid_lifecycle_ntfs_link_protection_and_promotion() -> TestResult {
    let sandbox = SandboxDir::scratch("scratch-ntfs")?;
    let (home, external_sentinel) = (sandbox.0.join("home"), sandbox.0.join("external-sentinel"));
    let scratch_root = home.join("scratch");
    for d in [home.join("userdata"), scratch_root.clone(), external_sentinel.clone()] { fs::create_dir_all(d)?; }
    fs::write(external_sentinel.join("sentinel.txt"), "DO_NOT_DELETE_SENTINEL_100%")?;

    let sqlite = Arc::new(SqliteKernel::open(&home.join("userdata/statev2.sqlite"))?);
    let dispatcher = open_dispatcher(&home, Arc::clone(&sqlite));
    let shell = dispatcher.shell_store();
    shell.start_configured(None, None, None, None, Default::default())?;
    let admin = admin_session();

    let uuid_proj_id = "proj_550e8400-e29b-41d4-a716-446655440000";
    rpc_unary(&dispatcher, "projects.mutate", json!({"type": "project.create", "commandId": "c-uuid-proj", "projectId": uuid_proj_id, "title": "Scratch", "workspaceRoot": scratch_root}), &admin).await?;
    let launched = rpc_unary(&dispatcher, "orchestration.launchThread", json!({"projectId": uuid_proj_id, "threadId": "thr_sc12345678", "commandId": "c-sc-launch", "title": "Quick Scratch Idea"}), &admin).await?;
    let scratch_dir = PathBuf::from(launched["projection"]["thread"]["worktreePath"].as_str().ok_or("missing scratch worktreePath")?);
    assert!(scratch_dir.is_dir());
    let dir_name = scratch_dir.file_name().and_then(|s| s.to_str()).ok_or("dir name")?;
    assert!(dir_name.contains("-quick-scratch-idea-12345678") && dir_name.as_bytes().get(4) == Some(&b'-') && dir_name.as_bytes().get(7) == Some(&b'-'), "unexpected scratch folder: {dir_name}");

    rpc_unary(&dispatcher, "orchestration.dispatchCommand", json!({"type": "thread.fork", "commandId": "c-side", "sourceThreadId": "thr_sc12345678", "targetThreadId": "thr_sc_side", "sourcePoint": {"type": "latest_stable"}, "sideChat": true, "createdBy": "user", "creationSource": "web"}), &admin).await?;
    rpc_unary(&dispatcher, "orchestration.dispatchCommand", json!({"type": "thread.create", "commandId": "c-sub-create", "projectId": uuid_proj_id, "threadId": "thr_sc_sub", "title": "Scratch Sub", "worktreePath": scratch_dir}), &admin).await?;
    let dir_str = scratch_dir.to_string_lossy().into_owned();
    sqlite.submit_write(move |tx| {
        tx.execute("UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.worktreePath',?1,'$.lineage.parentThreadId','thr_sc12345678','$.lineage.rootThreadId','thr_sc12345678','$.lineage.relationshipToParent','subagent') WHERE thread_id='thr_sc_sub'", [&dir_str])?;
        tx.execute("INSERT INTO orchestration_v2_projection_subagents(subagent_id,thread_id,run_id,parent_node_id,child_thread_id,provider,origin,status,updated_at,payload_json) VALUES ('sub_sc_1','thr_sc12345678','run_sc','node_sc','thr_sc_sub','codex','app_owned','completed','2026-12-20T00:00:00Z','{}')", [])?;
        Ok(())
    })?;
    rpc_unary(&dispatcher, "orchestration.dispatchCommand", json!({"type": "thread.create", "commandId": "c-evil", "projectId": uuid_proj_id, "threadId": "thr_sc_evil", "title": "Evil", "worktreePath": scratch_dir}), &admin).await?;
    for (tid, ok) in [("thr_sc12345678", true), ("thr_sc_side", true), ("thr_sc_sub", true), ("thr_sc_evil", false)] {
        probe_registered_checkout(&shell, tid, ok).await?;
    }
    rpc_unary(&dispatcher, "orchestration.dispatchCommand", json!({"type": "thread.delete", "commandId": "c-del-evil", "threadId": "thr_sc_evil"}), &admin).await?;

    let junction = scratch_dir.join("nested").join("ext-sentinel-link");
    fs::create_dir_all(junction.parent().ok_or("parent")?)?;
    create_dir_link(&junction, &external_sentinel)?;
    assert_eq!(fs::read_to_string(junction.join("sentinel.txt"))?, "DO_NOT_DELETE_SENTINEL_100%");

    let no_fs_write = session_with_scopes(&["orchestration:read", "orchestration:operate"]);
    let denied = dispatcher.dispatch("server.deleteThreadWithScratchFolder", json!({"threadId": "thr_sc12345678", "worktreePath": scratch_dir}), &no_fs_write).await;
    assert!(matches!(denied, Err(GatewayError::MissingScope { scope: "filesystem:write", .. })));
    assert!(scratch_dir.is_dir());

    let t0 = Instant::now();
    let del_res = rpc_unary(&dispatcher, "server.deleteThreadWithScratchFolder", json!({"threadId": "thr_sc12345678", "worktreePath": scratch_dir}), &admin).await?;
    let del_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert!(del_res["folderCleanupError"].is_null() && !scratch_dir.exists(), "cleanup failed: {del_res}");
    for tid in ["thr_sc12345678", "thr_sc_side", "thr_sc_sub"] {
        assert!(matches!(shell.thread_projection(tid), Err(GatewayError::NotFound { .. })), "{tid} remains");
    }
    assert_eq!(fs::read_to_string(external_sentinel.join("sentinel.txt"))?, "DO_NOT_DELETE_SENTINEL_100%");

    let promote_launch = rpc_unary(&dispatcher, "orchestration.launchThread", json!({"projectId": uuid_proj_id, "threadId": "thr_sc_promo888", "commandId": "c-sc-promo", "title": "Promote Me"}), &admin).await?;
    assert!(Path::new(promote_launch["projection"]["thread"]["worktreePath"].as_str().ok_or("promo dir")?).is_dir());
    let promoted = rpc_unary(&dispatcher, "projects.createFromThread", json!({"threadId": "thr_sc_promo888"}), &admin).await?;
    let new_pid = promoted["projectId"].as_str().ok_or("promoted projectId")?;
    assert_ne!(new_pid, uuid_proj_id);
    let promoted_thread = &shell.thread_projection("thr_sc_promo888")?["thread"];
    assert_eq!(promoted_thread["projectId"], new_pid);
    assert!(promoted_thread["worktreePath"].is_null());
    println!("[METRICS][scratch_ntfs] delete_with_scratch_ms={del_ms:.2} promoted_project={new_pid}");
    shell.shutdown_provider().await;
    drop((shell, dispatcher));
    sqlite.shutdown()?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_worktrees_multi_model_parallel_and_two_level_cascade_delete() -> TestResult {
    let sandbox = SandboxDir::new("wt-cascade")?;
    let (home, repo, wt_v1, wt_v2, rogue_dir) = (
        sandbox.0.join("home"), sandbox.0.join("repo"), sandbox.0.join("wt-v1"),
        sandbox.0.join("wt-v2"), sandbox.0.join("rogue-checkout"),
    );
    for d in [home.join("userdata"), repo.clone(), wt_v1.clone(), wt_v2.clone(), rogue_dir.clone()] { fs::create_dir_all(d)?; }
    git(&repo, &["init", "-b", "main"])?;
    fs::write(repo.join("README.md"), "stress repo\n")?;
    let setup_cmd = if cfg!(windows) { "echo %COOP_CODE_PROJECT_ROOT%^|%COOP_CODE_WORKTREE_PATH%> setup_marker.txt" }
        else { "printf '%s|%s' \"$COOP_CODE_PROJECT_ROOT\" \"$COOP_CODE_WORKTREE_PATH\" > setup_marker.txt" };
    fs::write(repo.join("coop-code.json"), json!({"scripts":[{"name":"init","command":setup_cmd,"runOnWorktreeCreate":true,"async":false}]}).to_string())?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "-m", "init with coop-code.json"])?;

    let sqlite = Arc::new(SqliteKernel::open(&home.join("userdata/statev2.sqlite"))?);
    let dispatcher = open_dispatcher(&home, Arc::clone(&sqlite));
    let shell = dispatcher.shell_store();
    let admin = admin_session();
    let s1 = rpc_unary(&dispatcher, "server.updateSettings", json!({"patch": {"worktreesDirectory": wt_v1}}), &admin).await?;
    assert_eq!(s1["previousWorktreesDirectories"], json!([]));
    rpc_unary(&dispatcher, "projects.mutate", json!({"type": "project.create", "commandId": "c-wt-proj", "projectId": "proj_wt", "title": "WT Repo", "workspaceRoot": repo}), &admin).await?;
    shell.start_configured(None, None, None, None, Default::default())?;

    let mm_t0 = Instant::now();
    let specs = [("thr_mm_1", "feat/mm-1", "codex", "gpt-5.4"), ("thr_mm_2", "feat/mm-2", "claudeAgent", "claude-sonnet-4-6"), ("thr_mm_3", "feat/mm-3", "claudeAgent", "claude-opus-4-6")];
    let mut rxs = [shell.subscribe_thread(specs[0].0), shell.subscribe_thread(specs[1].0), shell.subscribe_thread(specs[2].0)];
    let make_req = |(tid, branch, inst, model): (&str, &str, &str, &str)| {
        json!({"projectId":"proj_wt","threadId":tid,"commandId":format!("cmd-{tid}"),"title":tid,"modelSelection":{"instanceId":inst,"model":model},"workspaceStrategy":{"type":"worktree","baseRef":"HEAD","branch":branch},"initialMessage":{"messageId":format!("m-{tid}"),"text":"parallel worktree test","attachments":[]}})
    };
    let (r1, r2, r3) = tokio::join!(
        rpc_unary(&dispatcher, "orchestration.launchThread", make_req(specs[0]), &admin),
        rpc_unary(&dispatcher, "orchestration.launchThread", make_req(specs[1]), &admin),
        rpc_unary(&dispatcher, "orchestration.launchThread", make_req(specs[2]), &admin),
    );
    r1?; r2?; r3?;
    for (idx, (tid, ..)) in specs.iter().enumerate() {
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(30), rxs[idx].recv()).await??;
            if ev.event.event_type == "run.updated" && ev.event.payload["status"] == "failed" {
                assert_ne!(ev.event.payload["failure"]["message"], "Provider cannot start: unregistered checkout");
                break;
            }
        }
        let wt = PathBuf::from(shell.thread_projection(tid)?["thread"]["worktreePath"].as_str().ok_or("wt")?);
        assert!(wt.starts_with(&wt_v1) && fs::read_to_string(wt.join("setup_marker.txt"))?.contains('|'));
    }
    let mm_ms = mm_t0.elapsed().as_secs_f64() * 1000.0;

    let s2 = rpc_unary(&dispatcher, "server.updateSettings", json!({"patch": {"worktreesDirectory": wt_v2}}), &admin).await?;
    assert!(s2["previousWorktreesDirectories"].as_array().is_some_and(|a| a.iter().any(|v| v == &json!(wt_v1))));
    let mut rx_v2 = shell.subscribe_thread("thr_mm_v2");
    rpc_unary(&dispatcher, "orchestration.launchThread", make_req(("thr_mm_v2", "feat/mm-v2", "codex", "gpt-5.4")), &admin).await?;
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(30), rx_v2.recv()).await??;
        if ev.event.event_type == "run.updated" && ev.event.payload["status"] == "failed" { break; }
    }
    let wt2_path = PathBuf::from(shell.thread_projection("thr_mm_v2")?["thread"]["worktreePath"].as_str().ok_or("wt2")?);
    assert!(wt2_path.starts_with(&wt_v2) && wt2_path.join("setup_marker.txt").is_file());
    rpc_unary(&dispatcher, "orchestration.dispatchCommand", json!({"type":"thread.create","commandId":"c-rogue","projectId":"proj_wt","threadId":"thr_rogue","title":"Rogue","worktreePath":rogue_dir}), &admin).await?;
    for (tid, ok) in [("thr_mm_1", true), ("thr_mm_v2", true), ("thr_rogue", false)] { probe_registered_checkout(&shell, tid, ok).await?; }

    for (cid, tid) in [("c-froot", "thr_fam_root"), ("c-thr_fam_sub1", "thr_fam_sub1"), ("c-thr_fam_sub2", "thr_fam_sub2")] {
        rpc_unary(&dispatcher, "orchestration.dispatchCommand", json!({"type":"thread.create","commandId":cid,"projectId":"proj_wt","threadId":tid,"title":tid}), &admin).await?;
    }
    rpc_unary(&dispatcher, "orchestration.dispatchCommand", json!({"type":"thread.fork","commandId":"c-fside","sourceThreadId":"thr_fam_root","targetThreadId":"thr_fam_side","sourcePoint":{"type":"latest_stable"},"sideChat":true,"createdBy":"user","creationSource":"web"}), &admin).await?;
    sqlite.submit_write(|tx| {
        tx.execute_batch(
            "UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.lineage.parentThreadId','thr_fam_root','$.lineage.rootThreadId','thr_fam_root','$.lineage.relationshipToParent','subagent') WHERE thread_id='thr_fam_sub1';
             UPDATE orchestration_v2_projection_threads SET payload_json=json_set(payload_json,'$.lineage.parentThreadId','thr_fam_sub1','$.lineage.rootThreadId','thr_fam_root','$.lineage.relationshipToParent','subagent') WHERE thread_id='thr_fam_sub2';
             INSERT INTO orchestration_v2_projection_subagents(subagent_id,thread_id,run_id,parent_node_id,child_thread_id,provider,origin,status,started_at,updated_at,payload_json) VALUES
               ('sub_lvl1','thr_fam_root','run_froot','n_froot','thr_fam_sub1','codex','app_owned','running','2026-12-20T00:00:00Z','2026-12-20T00:00:00Z','{\"id\":\"sub_lvl1\",\"status\":\"running\"}'),
               ('sub_lvl2','thr_fam_sub1','run_fsub1','n_fsub1','thr_fam_sub2','codex','app_owned','running','2026-12-20T00:00:01Z','2026-12-20T00:00:01Z','{\"id\":\"sub_lvl2\",\"status\":\"running\"}');",
        )?;
        for (idx, tid) in ["thr_fam_root", "thr_fam_side", "thr_fam_sub1", "thr_fam_sub2"].iter().enumerate() {
            let (rid, ps) = (format!("run_fam_{idx}"), format!("ps_fam_{idx}"));
            tx.execute("INSERT INTO orchestration_v2_projection_runs(run_id,thread_id,ordinal,provider,status,requested_at,payload_json,provider_instance_id) VALUES (?1,?2,1,'codex','running','2026-12-20T00:00:00Z',json_object('id',?1,'status','running','ordinal',1),'codex')", (&rid, tid))?;
            tx.execute("INSERT INTO orchestration_v2_projection_runtime_requests(runtime_request_id,thread_id,node_id,kind,status,created_at,payload_json) VALUES (?1,?2,'n_req','approval','pending','2026-12-20T00:00:00Z',json_object('id',?1,'status','pending'))", (format!("req_fam_{idx}"), tid))?;
            tx.execute("INSERT INTO orchestration_v2_projection_provider_sessions(provider_session_id,thread_id,provider,status,updated_at,payload_json,provider_instance_id) VALUES (?1,?2,'codex','running','2026-12-20T00:00:00Z',json_object('id',?1,'status','running'),'codex')", (&ps, tid))?;
            tx.execute("INSERT INTO orchestration_v2_projection_provider_threads(provider_thread_id,thread_id,provider,provider_session_id,status,updated_at,payload_json,provider_instance_id) VALUES (?1,?2,'codex',?3,'ready','2026-12-20T00:00:00Z',json_object('id',?1),'codex')", (format!("pt_fam_{idx}"), tid, &ps))?;
            tx.execute("INSERT INTO orchestration_v2_projection_provider_session_bindings(provider_session_id,thread_id) VALUES (?1,?2)", (&ps, tid))?;
            tx.execute("INSERT INTO orchestration_v2_effect_outbox(effect_id,command_id,thread_id,effect_type,payload_json,status,available_at,created_at,updated_at) VALUES (?1,'seed',?2,'provider-turn.start','{}','pending','2026-12-20T00:00:00Z','2026-12-20T00:00:00Z','2026-12-20T00:00:00Z')", (format!("eff_fam_{idx}"), tid))?;
        }
        Ok(())
    })?;

    assert!(rpc_unary(&dispatcher, "orchestration.dispatchCommand", json!({"type":"thread.delete","commandId":"c-bad-del","threadId":"thr_fam_root","delegatedThreadIds":["thr_fam_sub1"]}), &admin).await.is_err());
    let del_t0 = Instant::now();
    rpc_unary(&dispatcher, "orchestration.dispatchCommand", json!({"type":"thread.delete","commandId":"c-cascade-2lvl","threadId":"thr_fam_root","delegatedThreadIds":["thr_fam_sub1","thr_fam_sub2"]}), &admin).await?;
    let cascade_ms = del_t0.elapsed().as_secs_f64() * 1000.0;

    let fam = "('thr_fam_root','thr_fam_side','thr_fam_sub1','thr_fam_sub2')";
    let deleted_order: Vec<String> = sqlite.read(|conn| {
        let mut st = conn.prepare("SELECT stream_id FROM orchestration_events WHERE command_id='c-cascade-2lvl' AND event_type='thread.deleted' ORDER BY sequence ASC")?;
        Ok(st.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
    })?;
    assert_eq!(deleted_order, vec!["thr_fam_sub2", "thr_fam_sub1", "thr_fam_side", "thr_fam_root"]);
    sqlite.read(|conn| {
        for (tbl, cond) in [
            ("orchestration_v2_projection_threads", format!("thread_id IN {fam}")),
            ("orchestration_v2_projection_runs", format!("thread_id IN {fam}")),
            ("orchestration_v2_projection_subagents", format!("thread_id IN {fam} OR child_thread_id IN {fam}")),
            ("orchestration_v2_projection_runtime_requests", format!("thread_id IN {fam}")),
            ("orchestration_v2_projection_provider_sessions", format!("thread_id IN {fam}")),
            ("orchestration_v2_projection_provider_threads", format!("thread_id IN {fam}")),
            ("orchestration_v2_projection_provider_session_bindings", format!("thread_id IN {fam}")),
            ("orchestration_v2_effect_outbox", format!("command_id='seed' AND thread_id IN {fam} AND status IN ('pending','running')")),
        ] {
            let cnt: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM {tbl} WHERE {cond}"), [], |r| r.get(0))?;
            assert_eq!(cnt, 0, "residual rows in {tbl}: {cnt}");
        }
        Ok(())
    })?;
    assert_eq!(shell.thread_projection("thr_mm_1")?["thread"]["id"], "thr_mm_1");
    println!("[METRICS][wt_cascade] multi_model_3wt_ms={mm_ms:.2} cascade_2lvl_delete_ms={cascade_ms:.2} deleted_order={deleted_order:?}");
    shell.shutdown_provider().await;
    drop((shell, dispatcher));
    sqlite.shutdown()?;
    Ok(())
}
