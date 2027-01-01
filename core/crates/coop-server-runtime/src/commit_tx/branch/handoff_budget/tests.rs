use super::*;
use coop_sqlite::SqliteKernel;
use serde_json::json;
use std::path::PathBuf;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TempDb {
    dir: PathBuf,
    kernel: SqliteKernel,
}

impl TempDb {
    fn open(tag: &str) -> TestResult<Self> {
        let dir = std::env::temp_dir().join(format!(
            "coop-hb-{tag}-{:016x}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir)?;
        let kernel = SqliteKernel::open(&dir.join("state.sqlite"))?;
        Ok(Self { dir, kernel })
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn seed_run(db: &rusqlite::Connection, tid: &str, run_id: &str, ord: i64, pt: &str) -> TestResult {
    db.execute(
        "INSERT OR IGNORE INTO orchestration_v2_projection_runs \
         (run_id,thread_id,ordinal,provider,provider_thread_id,status,requested_at,completed_at,payload_json,provider_instance_id) \
         VALUES (?1,?2,?3,'codex',?4,'completed','2026-01-01T00:00:00Z','2026-01-01T00:00:01Z',?5,'codex')",
        (run_id, tid, ord, pt, json!({"id":run_id,"ordinal":ord,"startedAt":"2026-01-01T00:00:00Z"}).to_string()),
    )?;
    Ok(())
}

fn insert_item(
    db: &rusqlite::Connection,
    scope: (&str, &str, &str),
    id: &str,
    ord: i64,
    kind: &str,
    payload: Value,
) -> TestResult {
    db.execute(
        "INSERT INTO orchestration_v2_projection_turn_items \
         (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json) \
         VALUES (?1,?2,?3,'n1',?4,?5,?6,'completed','2026-01-01T00:00:01Z',?7)",
        (id, scope.0, scope.1, scope.2, ord, kind, payload.to_string()),
    )?;
    Ok(())
}

#[test]
fn only_real_output_survives_source_attribution_and_switch_baselines() -> TestResult {
    let fixture = TempDb::open("output")?;
    fixture.kernel.submit_write(|tx| {
        for (ord, id, status, kind, payload) in [
            (1, "normal", "completed", "assistant_message", json!({"text":"Done"})),
            (2, "start", "failed", "error", json!({"failure":{"message":"Turn failed to start"}})),
            (3, "partial", "failed", "assistant_message", json!({"text":"Partial answer"})),
            (4, "stop", "interrupted", "command_execution", json!({"output":"14 passed"})),
            (5, "cancel", "cancelled", "file_change", json!({"changes":[{"path":"lib.rs"}]})),
            (6, "empty", "completed", "assistant_message", json!({"text":"  \n  "})),
            (7, "notice", "interrupted", "run_interrupt_result", json!({"message":"stopped"})),
            (8, "abort", "cancelled", "error", json!({"message":"cancelled"})),
            (9, "legacy", "interrupted", "assistant_message", json!({"text":""})),
            (10, "only-user", "failed", "user_message", json!({"text":"retry"})),
        ] {
            seed_run(tx, "t", id, ord, id).map_err(reject)?;
            tx.execute(
                "UPDATE orchestration_v2_projection_runs
                 SET status=?1,payload_json=json_set(payload_json,'$.modelSelection',
                      json_object('instanceId','codex','model',?2)) WHERE run_id=?2",
                (status, id),
            )?;
            insert_item(tx, ("t", id, id), &format!("u-{id}"), ord * 2, "user_message",
                json!({"text":"original request"})).map_err(reject)?;
            insert_item(tx, ("t", id, id), id, ord * 2 + 1, kind, payload).map_err(reject)?;
        }
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id,thread_id,run_id,role,streaming,created_at,updated_at,payload_json)
             VALUES ('legacy-answer','t','legacy','assistant',0,'now','now',json_object('text','legacy output'))",
            [],
        )?;
        Ok(())
    })?;
    fixture.kernel.read(|db| {
        let built = build_handoff_context(db, "t", 1, 10, "full_thread_summary", None, HANDOFF_BYTE_CAP)?
            .ok_or_else(|| reject("expected mixed handoff"))?;
        let expected = ["normal", "partial", "stop", "cancel", "legacy"];
        assert_eq!(built.sources.provider_threads, expected);
        let slugs: Vec<_> = built.sources.models.iter().filter_map(|m| m["model"].as_str()).collect();
        assert_eq!(slugs, expected);
        assert_eq!(built.sources.latest_run.as_deref(), Some("legacy"));
        assert!(built.summary_text.contains("Partial answer"));
        assert!(built.summary_text.contains("legacy output"));
        assert!(!built.summary_text.contains("Turn failed to start"));
        assert_eq!(latest_output(db, "t", 1, Some("start"))?, None);
        assert_eq!(latest_output(db, "t", 1, Some("cancel"))?, None);
        assert_eq!(latest_output(db, "t", 1, Some("stop"))?, Some((4, "stop".into())));
        assert_eq!(previous_selection(db, "t", 1)?, Some(json!({"instanceId":"codex","model":"legacy"})));
        assert_eq!(previous_selection(db, "t", 10)?, None);
        let rejected = build_handoff_context(db, "t", 2, 2, "full_thread_summary", None, HANDOFF_BYTE_CAP)?
            .ok_or_else(|| reject("expected historical user text"))?;
        assert!(rejected.sources.latest_run.is_none());
        assert!(rejected.sources.models.is_empty());
        assert!(rejected.sources.instances.is_empty());
        assert!(rejected.sources.provider_threads.is_empty());
        Ok(())
    })?;
    Ok(())
}

#[test]
fn oversized_one_off_answer_is_truncated_but_not_reassigned_to_saved_model() -> TestResult {
    let fixture = TempDb::open("one-off-budget")?;
    fixture.kernel.submit_write(|tx| {
        seed_run(tx, "t", "run", 1, "saved-pt").map_err(reject)?;
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET payload_json=json_set(payload_json,
                '$.modelSelection',json_object('instanceId','codex','model','saved'),
                '$.oneOffModelSelection',json_object('instanceId','antigravity','model','once'))
             WHERE run_id='run'",
            [],
        )?;
        let scope = ("t", "run", "saved-pt");
        insert_item(tx, scope, "question", 1, "user_message", json!({"text":"question"})).map_err(reject)?;
        insert_item(tx, scope, "answer", 2, "assistant_message",
            json!({"text":"答复".repeat(10_000)})).map_err(reject)?;
        Ok(())
    })?;
    fixture.kernel.read(|db| {
        let built = build_handoff_context(db, "t", 1, 1, "full_thread_summary", None, MIN_HANDOFF_BYTE_CAP)?
            .ok_or_else(|| reject("missing handoff"))?;
        assert_eq!(built.sources.instances, ["antigravity"]);
        assert_eq!(built.sources.models, [json!({"instanceId":"antigravity","model":"once"})]);
        assert_eq!(built.selected_items.len(), 2);
        assert!(built.summary_text.contains("答复") && built.summary_text.contains("...[truncated]"));
        assert!(built.summary_text.len() <= MIN_HANDOFF_BYTE_CAP);
        assert_eq!(latest_output(db, "t", 1, Some("saved-pt"))?, None);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn interrupt_source_survives_handoff_even_before_model_output() -> TestResult {
    let fixture = TempDb::open("interrupt-source")?;
    fixture.kernel.submit_write(|tx| {
        seed_run(tx, "t", "r", 1, "pt").map_err(reject)?;
        tx.execute(
            "UPDATE orchestration_v2_projection_runs SET status='interrupted' WHERE run_id='r'",
            [],
        )?;
        for (ordinal, source, message) in [
            (1, "parent_cancel", ""),
            (2, "budget_guard", "limit reached"),
            (3, "user", "stop"),
            (4, "system", ""),
        ] {
            insert_item(tx, ("t", "r", "pt"), source, ordinal, "run_interrupt_result",
                json!({"interruptSource":source,"message":message})).map_err(reject)?;
        }
        Ok(())
    })?;
    let built = fixture.kernel.read(|db| {
        build_handoff_context(db, "t", 1, 1, "full_thread_summary", None, HANDOFF_BYTE_CAP)
    })?.ok_or("missing interruption handoff")?;
    assert_eq!(built.selected_items.len(), 4);
    for (item, text) in built.selected_items.iter().zip([
        "[interruptSource=parent_cancel]",
        "[interruptSource=budget_guard] limit reached",
        "[interruptSource=user] stop",
        "[interruptSource=system]",
    ]) {
        assert_eq!(item["text"], text);
        assert!(built.summary_text.contains(text));
    }
    assert!(built.sources.latest_run.is_none());
    assert!(built.sources.models.is_empty());
    Ok(())
}

#[test]
fn nine_turn_item_kinds_extraction_and_utf8_tail_truncation() -> TestResult {
    let db_box = TempDb::open("9kinds")?;
    let huge_cn_prefix = format!("HEAD_NOISE_0001_{}", "编译日志填充".repeat(200));
    let tail_marker = "错误堆栈末尾FINAL_TEST_FAILURE_TAIL_42";
    let cmd_out = format!("{huge_cn_prefix}\n{tail_marker}");
    let long_cn_pattern = "中文检索关键词".repeat(60); // > 300 UTF-8 bytes
    db_box.kernel.submit_write(move |tx| {
        let _ = seed_run(tx, "t1", "r1", 1, "pt1");
        let items = [
            ("i1", 1, "user_message", json!({"text":"user问好"})),
            ("i2", 2, "assistant_message", json!({"text":"assistant回复"})),
            ("i3", 3, "command_execution", json!({"input":"cargo test","exitCode":101,"output":cmd_out})),
            ("i4", 4, "file_change", json!({"fileName":"src/single_only.rs"})),
            ("i5", 5, "proposed_plan", json!({"markdown":"## Plan\n1. Fix"})),
            ("i6", 6, "error", json!({"failure":{"message":"rate limit"}})),
            ("i7", 7, "run_interrupt_result", json!({"message":"stopped by user"})),
            ("i8", 8, "dynamic_tool", json!({"toolName":"read_file","input":{"huge":"SECRET_ARG_999"},"output":{"huge":"SECRET_OUT_999"}})),
            ("i9", 9, "dynamic_tool", json!({"toolName":null,"title":"mcp_fallback_tool","input":{"x":1}})),
            ("i10", 10, "web_search", json!({
                "patterns": [long_cn_pattern, "rust ceil_char_boundary"],
                "queries": ["q3", "q4"],
                "urls": ["https://a.example", "https://overflow6.example"],
                "results": [{"url":"https://ignored.example","snippet":"PAGE_BODY_DO_NOT_INLINE"}]
            })),
        ];
        for (id, ord, kind, payload) in items {
            let _ = insert_item(tx, ("t1", "r1", "pt1"), id, ord, kind, payload);
        }
        Ok(())
    })?;

    let built = db_box
        .kernel
        .read(|db| build_handoff_context(db, "t1", 1, 1, "full_thread_summary", None, HANDOFF_BYTE_CAP))?
        .ok_or("expected handoff")?;
    assert_eq!(built.selected_items.len(), 10);
    let txt = &built.summary_text;
    assert!(txt.contains("stopped by user"));
    assert!(!txt.contains("interruptSource"));
    assert!(txt.contains("...[truncated]\n"), "missing tail truncation prefix: {txt}");
    assert!(txt.contains(tail_marker), "lost error stack tail");
    assert!(!txt.contains("HEAD_NOISE_0001"), "retained truncated head noise");
    let cmd_item = built.selected_items.iter().find(|v| v["itemId"] == "i3").ok_or("missing i3")?;
    let cmd_text = cmd_item["text"].as_str().ok_or("missing cmd text")?;
    let tail_slice = cmd_text.split("...[truncated]\n").nth(1).ok_or("missing tail slice")?;
    assert!(tail_slice.len() <= 2_048, "tail slice exceeded 2048 bytes: {}", tail_slice.len());
    let ws_item = built.selected_items.iter().find(|v| v["itemId"] == "i10").ok_or("missing i10")?;
    let ws_text = ws_item["text"].as_str().ok_or("missing ws text")?;
    let ws_terms_part = ws_text
        .strip_prefix("Web search: ")
        .and_then(|s| s.strip_suffix(" (results not included)"))
        .ok_or("bad web_search format")?;
    let ws_terms: Vec<&str> = ws_terms_part.split(", ").collect();
    assert_eq!(ws_terms.len(), 5, "expected 5 capped web_search terms: {ws_terms:?}");
    for term in ws_terms {
        assert!(term.len() <= 300, "web_search term exceeded 300 bytes: {}", term.len());
    }
    assert!(txt.contains("File change: src/single_only.rs"));
    assert!(txt.contains("Tool call: read_file (arguments and result not included)"));
    assert!(txt.contains("Tool call: mcp_fallback_tool (arguments and result not included)"));
    assert!(!txt.contains("SECRET_ARG_999") && !txt.contains("SECRET_OUT_999"));
    assert!(txt.contains("Web search: ") && txt.contains("(results not included)"));
    assert!(!txt.contains("https://overflow6.example"), "must cap web_search terms at 5");
    assert!(!txt.contains("PAGE_BODY_DO_NOT_INLINE"), "must never inline web_search snippets");
    for msg in &built.selected_items {
        assert!(matches!(msg["role"].as_str(), Some("user" | "assistant")));
        assert_eq!(msg["threadId"], "t1");
        assert!(msg["itemId"].is_string() && msg["kind"].is_string() && msg["status"].is_string());
        assert_eq!(msg["providerThreadId"], "pt1");
    }
    Ok(())
}

#[test]
fn four_tier_priority_and_chronological_order() -> TestResult {
    let db_box = TempDb::open("4tier")?;
    let pad_dialogue = "D".repeat(700);
    let pad_activity = "A".repeat(700);
    db_box.kernel.submit_write(move |tx| {
        let _ = seed_run(tx, "t4", "r1", 1, "pt1");
        let rows: Vec<(&str, i64, &str, Value)> = vec![
            ("u-first", 1, "user_message", json!({"text":"ANCHOR_FIRST_USER"})),
            ("act-old-cmd", 2, "command_execution", json!({"input":"old_cmd","exitCode":0,"output":pad_activity})),
            ("fc-old", 3, "file_change", json!({"fileName":"src/old.rs"})),
            ("dlg-plan", 4, "proposed_plan", json!({"markdown":format!("TIER3_PLAN_{pad_dialogue}")})),
            ("act-mid-tool", 5, "dynamic_tool", json!({"toolName":format!("mid_tool_{}", "t".repeat(250))})),
            ("fc-latest", 6, "file_change", json!({"fileName":"src/latest_fc.rs"})),
            ("ws-latest", 7, "web_search", json!({"patterns":["LATEST_WEB_QUERY"]})),
            ("a-latest", 8, "assistant_message", json!({"text":"ANCHOR_LATEST_ASSISTANT"})),
            ("u-latest", 9, "user_message", json!({"text":"ANCHOR_LATEST_USER"})),
        ];
        for (id, ord, kind, payload) in rows {
            let _ = insert_item(tx, ("t4", "r1", "pt1"), id, ord, kind, payload);
        }
        Ok(())
    })?;

    // Budget sized to hold Tier 1 (3) + Tier 2 (2) + Tier 3 (1 dialogue) while dropping Tier 4 older activity.
    let cap = 2_850;
    let built = db_box
        .kernel
        .read(|db| build_handoff_context(db, "t4", 1, 1, "full_thread_summary", None, cap))?
        .ok_or("expected handoff")?;
    assert!(
        built.summary_text.len() <= cap,
        "summary {} exceeded cap {cap}",
        built.summary_text.len()
    );
    let ids: Vec<&str> = built
        .selected_items
        .iter()
        .filter_map(|v| v["itemId"].as_str())
        .collect();
    for required in ["u-first", "fc-latest", "ws-latest", "a-latest", "u-latest", "dlg-plan"] {
        assert!(ids.contains(&required), "missing priority item {required}; got {ids:?}");
    }
    assert!(!ids.contains(&"act-old-cmd"), "Tier-4 old cmd should be omitted before Tier-3 dialogue: {ids:?}");
    // Verify chronological ordering matches original item sequence.
    let order = |id: &str| {
        built
            .summary_text
            .find(&format!("item={id};"))
            .unwrap_or(usize::MAX)
    };
    assert!(order("u-first") < order("dlg-plan"));
    assert!(order("dlg-plan") < order("fc-latest"));
    assert!(order("fc-latest") < order("ws-latest"));
    assert!(order("ws-latest") < order("a-latest"));
    assert!(order("a-latest") < order("u-latest"));
    Ok(())
}

#[test]
fn exact_byte_cap_and_single_anchor_truncation_fallback() -> TestResult {
    let db_box = TempDb::open("exact")?;
    db_box.kernel.submit_write(|tx| {
        let _ = seed_run(tx, "t-many", "r1", 1, "pt1");
        for i in 1..=35 {
            let id = format!("turn-item-long-identifier-{i:04}");
            let body = format!("message {i}: {}", "汉字内容".repeat(40));
            let kind = if i % 2 == 1 { "user_message" } else { "assistant_message" };
            let _ = insert_item(tx, ("t-many", "r1", "pt1"), &id, i, kind, json!({"text": body}));
        }
        let _ = seed_run(tx, "t-huge", "r2", 1, "pt2");
        let giant_cn = "超大锚点内容".repeat(1_500);
        let _ = insert_item(tx, ("t-huge", "r2", "pt2"), "huge-anchor", 1, "user_message", json!({"text": giant_cn}));
        Ok(())
    })?;

    for cap in [1_500usize, 2_500, 4_096, 8_000] {
        let built = db_box
            .kernel
            .read(|db| build_handoff_context(db, "t-many", 1, 1, "full_thread_summary", Some("Prefix."), cap))?
            .ok_or("expected handoff")?;
        assert!(
            built.summary_text.len() <= cap,
            "summary {} exceeded strict cap {cap}",
            built.summary_text.len()
        );
        assert!(built.omitted_item_ids.len() <= MAX_OMITTED_IDS);
    }

    let fallback = db_box
        .kernel
        .read(|db| build_handoff_context(db, "t-huge", 1, 1, "full_thread_summary", None, MIN_HANDOFF_BYTE_CAP))?
        .ok_or("expected fallback handoff")?;
    assert!(fallback.summary_text.len() <= MIN_HANDOFF_BYTE_CAP);
    assert!(fallback.summary_text.contains("...[truncated]"));
    assert_eq!(fallback.selected_items.len(), 1);
    assert_eq!(fallback.selected_items[0]["itemId"], "huge-anchor");
    Ok(())
}

#[test]
fn target_window_uses_valid_selection_then_instance_scoped_history() -> TestResult {
    let fixture = TempDb::open("target-window")?;
    fixture.kernel.submit_write(|tx| {
        for (id, instance, usage) in [
            ("current", "work", json!({"maxTokens":8000})),
            ("missing", "work", json!({"maxTokens":"bad"})),
            ("switched", "work", json!({"maxTokens":7000,"model":"different"})),
            ("foreign", "other", json!({"maxTokens":9999})),
        ] {
            tx.execute(
                "INSERT INTO orchestration_v2_projection_provider_threads
                 (provider_thread_id,thread_id,provider,status,updated_at,payload_json,driver,provider_instance_id)
                 VALUES (?1,'t',?2,'idle','now',?3,'codex',?2)",
                (id, instance, json!({"contextUsage":usage}).to_string()),
            )?;
        }
        for (ord, thread, model, limit) in [
            (1, "current", "target", json!(6000)),
            (2, "current", "target", json!(false)),
            (3, "current", "target", json!(JS_MAX_SAFE_INTEGER + 1)),
            (4, "current", "target", json!("12000")),
            (5, "current", "different", json!(16000)),
            (6, "foreign", "target", json!(30000)),
        ] {
            tx.execute(
                "INSERT INTO orchestration_v2_projection_provider_turns
                 (provider_turn_id,thread_id,provider_thread_id,node_id,ordinal,status,payload_json)
                 VALUES (?1,'t',?2,'n',?3,'completed',?4)",
                (format!("turn-{ord}"), thread, ord,
                 json!({"model":model,"tokenUsage":{"maxTokens":limit}}).to_string()),
            )?;
        }
        Ok(())
    })?;
    fixture.kernel.read(|db| {
        let lookup = |thread, selection| {
            lookup_target_context_window_tokens(db, "t", thread, &json!({"modelSelection":selection}))
        };
        let limit = lookup("current", json!({"maxContextTokens":4000,"contextWindow":9000}))?;
        assert_eq!(limit, Some(4000));
        assert_eq!(effective_handoff_byte_cap(limit, 200), 2800);
        assert_eq!(lookup("current", json!({"contextWindow":0,"maxTokens":3000}))?, Some(3000));
        assert_eq!(lookup("current", json!({"limits":{"input":2000,"context":7000}}))?, Some(2000));
        assert_eq!(lookup("current", json!({"window":{"limit":5000}}))?, Some(5000));
        let selection = json!({"instanceId":"work","model":"target","autoCompactThreshold":3500,
                               "maxContextTokens":JS_MAX_SAFE_INTEGER + 1});
        assert_eq!(lookup("current", selection.clone())?, Some(8000));
        assert_eq!(lookup("missing", selection.clone())?, Some(6000));
        assert_eq!(lookup("switched", selection.clone())?, Some(6000));
        assert_eq!(lookup("foreign", selection)?, Some(6000));
        assert_eq!(lookup("missing", json!({"instanceId":"work","model":"unknown"}))?, None);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn effective_handoff_byte_cap_known_and_unknown_windows() {
    assert_eq!(effective_handoff_byte_cap(Some(200_000), 1_000), HANDOFF_BYTE_CAP);
    assert_eq!(effective_handoff_byte_cap(Some(32_000), 2_000), 22_000);
    assert_eq!(effective_handoff_byte_cap(Some(128_000), 60_000), 36_000);
    assert_eq!(effective_handoff_byte_cap(Some(4_096), 2_000), 1_072);
    assert_eq!(effective_handoff_byte_cap(Some(4_096), 3_500), 0);
    assert_eq!(effective_handoff_byte_cap(Some(0), 500), HANDOFF_BYTE_CAP);
    assert_eq!(effective_handoff_byte_cap(None, 500), HANDOFF_BYTE_CAP);
    let converged = effective_handoff_byte_cap(None, 40_000);
    assert!((MIN_HANDOFF_BYTE_CAP..HANDOFF_BYTE_CAP).contains(&converged));
    assert_eq!(effective_handoff_byte_cap(None, 120_000), MIN_HANDOFF_BYTE_CAP);
}

#[test]
fn scheduled_fresh_context_runs_are_isolated_from_handoff_history_and_boundary() -> TestResult {
    let fixture = TempDb::open("sched-fresh")?;
    fixture.kernel.submit_write(|tx| {
        seed_run(tx, "t-s", "r1", 1, "pt-main").map_err(reject)?;
        insert_item(tx, ("t-s", "r1", "pt-main"), "u1", 1, "user_message", json!({"text": "MAIN_USER_1"}))
            .map_err(reject)?;
        insert_item(tx, ("t-s", "r1", "pt-main"), "a1", 2, "assistant_message", json!({"text": "MAIN_REPLY_1"}))
            .map_err(reject)?;

        // Scheduled + freshContext=true with turn_items and messages (excluded from both queries).
        seed_run(tx, "t-s", "r2-sched-fresh", 2, "pt-cron-2").map_err(reject)?;
        tx.execute(
            "UPDATE orchestration_v2_projection_runs
             SET payload_json=json_set(payload_json,'$.freshContext',json('true'),'$.userMessageId','m2-user')
             WHERE run_id='r2-sched-fresh'",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id,thread_id,run_id,role,streaming,created_at,updated_at,payload_json)
             VALUES
               ('m2-user','t-s','r2-sched-fresh','user',0,'2026-01-01T00:01:00Z','2026-01-01T00:01:00Z',
                json_object('text','CRON_FRESH_PROMPT_2','scheduledTaskId','job-fresh')),
               ('m2-asst','t-s','r2-sched-fresh','assistant',0,'2026-01-01T00:01:01Z','2026-01-01T00:01:01Z',
                json_object('text','CRON_FRESH_REPLY_2'))",
            [],
        )?;
        insert_item(tx, ("t-s", "r2-sched-fresh", "pt-cron-2"), "u2", 3, "user_message",
            json!({"text": "CRON_FRESH_PROMPT_2", "scheduledTaskId": "job-fresh"})).map_err(reject)?;
        insert_item(tx, ("t-s", "r2-sched-fresh", "pt-cron-2"), "cmd2", 4, "command_execution",
            json!({"input": "cron-check", "exitCode": 0, "output": "CRON_FRESH_CMD_2"})).map_err(reject)?;
        insert_item(tx, ("t-s", "r2-sched-fresh", "pt-cron-2"), "a2", 5, "assistant_message",
            json!({"text": "CRON_FRESH_REPLY_2"})).map_err(reject)?;

        // Scheduled + freshContext=true with messages only (legacy fallback query).
        seed_run(tx, "t-s", "r3-sched-legacy", 3, "pt-cron-3").map_err(reject)?;
        tx.execute(
            "UPDATE orchestration_v2_projection_runs
             SET payload_json=json_set(payload_json,'$.freshContext',json('true'),'$.userMessageId','m3-user')
             WHERE run_id='r3-sched-legacy'",
            [],
        )?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id,thread_id,run_id,role,streaming,created_at,updated_at,payload_json)
             VALUES
               ('m3-user','t-s','r3-sched-legacy','user',0,'2026-01-01T00:02:00Z','2026-01-01T00:02:00Z',
                json_object('text','CRON_LEGACY_PROMPT_3','scheduledTaskId','job-legacy')),
               ('m3-asst','t-s','r3-sched-legacy','assistant',0,'2026-01-01T00:02:01Z','2026-01-01T00:02:01Z',
                json_object('text','CRON_LEGACY_REPLY_3'))",
            [],
        )?;

        // Scheduled WITHOUT freshContext (shared session, must be kept).
        seed_run(tx, "t-s", "r4-sched-shared", 4, "pt-main").map_err(reject)?;
        tx.execute(
            "INSERT INTO orchestration_v2_projection_messages
             (message_id,thread_id,run_id,role,streaming,created_at,updated_at,payload_json)
             VALUES
               ('m4-user','t-s','r4-sched-shared','user',0,'2026-01-01T00:03:00Z','2026-01-01T00:03:00Z',
                json_object('text','CRON_SHARED_PROMPT_4','scheduledTaskId','job-shared')),
               ('m4-asst','t-s','r4-sched-shared','assistant',0,'2026-01-01T00:03:01Z','2026-01-01T00:03:01Z',
                json_object('text','CRON_SHARED_REPLY_4'))",
            [],
        )?;

        // Scheduled + freshContext=true with turn_items only (no messages row).
        seed_run(tx, "t-s", "r5-sched-items", 5, "pt-cron-5").map_err(reject)?;
        tx.execute(
            "UPDATE orchestration_v2_projection_runs
             SET payload_json=json_set(payload_json,'$.freshContext',json('true'))
             WHERE run_id='r5-sched-items'",
            [],
        )?;
        insert_item(tx, ("t-s", "r5-sched-items", "pt-cron-5"), "u5", 6, "user_message",
            json!({"text": "CRON_ITEM_ONLY_PROMPT_5", "scheduledTaskId": "job-items"})).map_err(reject)?;
        insert_item(tx, ("t-s", "r5-sched-items", "pt-cron-5"), "a5", 7, "assistant_message",
            json!({"text": "CRON_ITEM_ONLY_REPLY_5"})).map_err(reject)?;
        Ok(())
    })?;

    fixture.kernel.read(|db| {
        assert_eq!(context_boundary_ordinal(db, "t-s")?, 0);
        let items = load_historical_items(db, "t-s", 1, 5)?;
        let run_ids: Vec<&str> = items.iter().map(|i| i.run_id.as_str()).collect();
        assert_eq!(run_ids, ["r1", "r1", "r4-sched-shared", "r4-sched-shared"]);
        let built = build_handoff_context(db, "t-s", 1, 5, "full_thread_summary", None, HANDOFF_BYTE_CAP)?
            .ok_or_else(|| reject("expected handoff"))?;
        assert!(built.summary_text.contains("MAIN_USER_1") && built.summary_text.contains("MAIN_REPLY_1"));
        assert!(built.summary_text.contains("CRON_SHARED_PROMPT_4") && built.summary_text.contains("CRON_SHARED_REPLY_4"));
        for leaked in [
            "CRON_FRESH_PROMPT_2", "CRON_FRESH_CMD_2", "CRON_FRESH_REPLY_2",
            "CRON_LEGACY_PROMPT_3", "CRON_LEGACY_REPLY_3",
            "CRON_ITEM_ONLY_PROMPT_5", "CRON_ITEM_ONLY_REPLY_5",
        ] {
            assert!(!built.summary_text.contains(leaked), "leaked {leaked}");
        }
        assert_eq!(latest_output(db, "t-s", 1, None)?, Some((4, "r4-sched-shared".into())));
        Ok(())
    })?;

    // Non-scheduled freshContext=true (/clear) advances the boundary and remains included.
    fixture.kernel.submit_write(|tx| {
        seed_run(tx, "t-s", "r6-user-clear", 6, "pt-clear").map_err(reject)?;
        tx.execute(
            "UPDATE orchestration_v2_projection_runs
             SET payload_json=json_set(payload_json,'$.freshContext',json('true'))
             WHERE run_id='r6-user-clear'",
            [],
        )?;
        insert_item(tx, ("t-s", "r6-user-clear", "pt-clear"), "u6", 8, "user_message",
            json!({"text": "AFTER_CLEAR_6"})).map_err(reject)?;
        insert_item(tx, ("t-s", "r6-user-clear", "pt-clear"), "a6", 9, "assistant_message",
            json!({"text": "CLEAR_REPLY_6"})).map_err(reject)?;
        Ok(())
    })?;
    fixture.kernel.read(|db| {
        assert_eq!(context_boundary_ordinal(db, "t-s")?, 6);
        let built = build_handoff_context(db, "t-s", 6, 6, "full_thread_summary", None, HANDOFF_BYTE_CAP)?
            .ok_or_else(|| reject("expected post-clear handoff"))?;
        assert!(built.summary_text.contains("AFTER_CLEAR_6"));
        assert!(built.summary_text.contains("CLEAR_REPLY_6"));
        Ok(())
    })?;
    Ok(())
}
