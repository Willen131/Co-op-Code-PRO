//! Module 8.1 (11-driver e2e simulation matrix) & Module 8.2 (cross-language Effect Schema golden producer).
mod provider_matrix_support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use coop_server_runtime::EventSink;
use coop_sqlite::SqliteKernel;
use provider_matrix_support::{
    MATRIX_DRIVERS, Sandbox, TestResult, accept_ready_conn, assert_conn_closed_on_reap,
    create_thread, dispatch_msg, env_cmd, golden_export, run_status, run_turn,
    start_matrix_service, wait_streaming,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

#[tokio::test]
async fn successful_turn_settles_only_registered_children() -> TestResult {
    use coop_context_diet::{SubagentGateConfig, VerifyStatus};
    use coop_primitives::ThreadId;

    let sb = Sandbox::new("registered-child")?;
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let service = start_matrix_service(&sink, &sb.0, &sb.0.join("driver.log"), &[])?;
    let gate = service.receipt_gate();
    let child = ThreadId::new("registered")?;
    gate.register_gate_config(child.clone(), SubagentGateConfig::default());
    let mut sec = 1;
    for tid in ["registered", "ordinary"] {
        create_thread(&sink, &format!("create-{tid}"), tid, "pi", "approval-required", &mut sec)?;
        let command = format!("dispatch-{tid}");
        run_turn(
            (&sink, &service, &sb.0),
            (&command, tid, &format!("message-{tid}")),
            "finish task",
            ("pi", "claude-sonnet-4"),
            &mut sec,
        ).await?;
        assert_eq!(run_status(&kernel, tid, &format!("run:{command}"))?, "completed");
    }
    let receipt = gate.get_verified_receipt(&child).ok_or("missing receipt")?;
    assert_eq!(receipt.verify_status, VerifyStatus::Skipped);
    assert!(gate.get_verified_receipt(&ThreadId::new("ordinary")?).is_none());
    service.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn matrix_01_all_11_drivers_normal_streaming_and_edge_cases() -> TestResult {
    let sb = Sandbox::new("m01-normal")?;
    let log = sb.0.join("fake.log");
    let img = sb.0.join("sample.png");
    std::fs::write(&img, TINY_PNG)?;
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let svc = start_matrix_service(&sink, &sb.0, &log, &[])?;
    let rt = (&sink, &svc, sb.0.as_path());
    let mut sec = 1u32;

    for entry in MATRIX_DRIVERS {
        let tid = format!("t-norm-{}", entry.instance);
        create_thread(&sink, &format!("cr-{tid}"), &tid, entry.instance, "approval-required", &mut sec)?;
        let prompt = match entry.instance {
            "antigravity" => "[STOP_REASON:max_tokens] explain",
            "kiro" => "[STOP_REASON:max_turn_requests] explain",
            "grok" => "[STOP_REASON:stop_sequence] explain",
            _ => "normal streaming turn",
        };
        let cid = format!("m1-{tid}");
        if entry.instance == "pi" {
            let commit = dispatch_msg(
                &sink,
                (&cid, &tid, &format!("msg-{tid}")),
                prompt,
                (entry.instance, entry.model),
                json!([{"id":"img-1","type":"image","name":"sample.png","mimeType":"image/png"}]),
                &mut sec,
            )?;
            svc.submit_with_images(&commit, &sb.0, vec![img.clone()])?;
            svc.drain().await?;
        } else {
            run_turn(rt, (&cid, &tid, &format!("msg-{tid}")), prompt, (entry.instance, entry.model), &mut sec).await?;
        }
        let st = run_status(&kernel, &tid, &format!("run:{cid}"))?;
        assert_eq!(st, "completed", "driver {} failed normal turn", entry.instance);
        let text: String = kernel.read(|db| {
            Ok(db.query_row(
                "SELECT json_extract(payload_json,'$.text') FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND role='assistant' ORDER BY created_at DESC LIMIT 1",
                [&tid],
                |r| r.get(0),
            )?)
        })?;
        assert!(!text.trim().is_empty(), "driver {} persisted empty assistant text", entry.instance);
        if entry.instance == "cursor" {
            assert!(
                text.contains("cursor-b1:") && text.contains("cursor-b2:"),
                "cursor dropped multi-text block: {text}"
            );
        }
    }

    // Cursor pure-tool turn (missing `result`) & Pi pure-tool turn (`agent_settled` without assistant text flag).
    for (inst, model) in [("cursor", "sonnet-4.5"), ("pi", "claude-sonnet-4")] {
        let tid = format!("t-puretool-{inst}");
        create_thread(&sink, &format!("cr-{tid}"), &tid, inst, "full-access", &mut sec)?;
        let cid = format!("pt-{inst}");
        run_turn(rt, (&cid, &tid, &format!("msg-{tid}")), "[PURE_TOOL] tool only", (inst, model), &mut sec).await?;
        assert_eq!(run_status(&kernel, &tid, &format!("run:{cid}"))?, "completed", "{inst} pure-tool turn failed");
    }

    let raw_log = std::fs::read_to_string(&log)?;
    assert!(
        raw_log.contains("pi|turn|") && (raw_log.contains("sample.png") || raw_log.contains("\"images\"")),
        "Pi turn did not receive image attachment reference/payload: {raw_log}"
    );
    svc.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn matrix_02_all_11_drivers_upstream_error_stderr_and_redaction() -> TestResult {
    let sb = Sandbox::new("m02-error")?;
    let log = sb.0.join("fake.log");
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let svc = start_matrix_service(&sink, &sb.0, &log, &[])?;
    let rt = (&sink, &svc, sb.0.as_path());
    let mut sec = 1u32;

    for entry in MATRIX_DRIVERS {
        let tid = format!("t-err-{}", entry.instance);
        create_thread(&sink, &format!("cr-{tid}"), &tid, entry.instance, "full-access", &mut sec)?;
        let prompt = if matches!(entry.instance, "codex" | "antigravity") {
            "[ERROR_SECRET] [HUGE] trigger error"
        } else {
            "[ERROR_SECRET] trigger error"
        };
        let cid = format!("err-{}", entry.instance);
        run_turn(rt, (&cid, &tid, &format!("msg-{tid}")), prompt, (entry.instance, entry.model), &mut sec).await?;
        assert_eq!(run_status(&kernel, &tid, &format!("run:{cid}"))?, "failed", "{} should fail", entry.instance);
        let raw_err: String = kernel.read(|db| {
            Ok(db.query_row(
                "SELECT payload_json FROM orchestration_v2_projection_turn_items \
                 WHERE thread_id=?1 AND run_id=?2 AND type='error' AND status='failed' LIMIT 1",
                (&tid, format!("run:{cid}")),
                |r| r.get(0),
            )?)
        })?;
        let item: Value = serde_json::from_str(&raw_err)?;
        let msg = item["failure"]["message"].as_str().ok_or("missing failure.message")?;
        assert!(!msg.trim().is_empty(), "{} empty failure message", entry.instance);
        assert!(msg.encode_utf16().count() <= 4096, "{} failure message > 4096 UTF-16", entry.instance);
        assert!(!msg.contains("sk-secret123456"), "{} leaked secret in failure.message: {msg}", entry.instance);
        assert!(msg.contains("UPSTREAM_ERR_"), "{} lost real upstream error detail: {msg}", entry.instance);
    }
    svc.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn matrix_03_stale_resume_and_v1_permission_self_healing() -> TestResult {
    let sb = Sandbox::new("m03-heal")?;
    let log = sb.0.join("fake.log");
    let postrun_flag = sb.0.join("postrun.flag");
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let svc = start_matrix_service(
        &sink,
        &sb.0,
        &log,
        &[("COOP_FAKE_POSTRUN_ONCE", &postrun_flag.to_string_lossy())],
    )?;
    let rt = (&sink, &svc, sb.0.as_path());
    let mut sec = 1u32;

    let assert_healed_run = |tid: &str, run2_id: &str, old_ref: &str| -> TestResult<String> {
        let (st2, ho_raw, ti_raw, new_ref, strength): (String, String, String, String, String) = kernel.read(|db| {
            Ok((
                db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2", (tid, run2_id), |r| r.get(0))?,
                db.query_row("SELECT payload_json FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1 AND target_run_id=?2 LIMIT 1", (tid, run2_id), |r| r.get(0))?,
                db.query_row("SELECT payload_json FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND run_id=?2 AND type='handoff' LIMIT 1", (tid, run2_id), |r| r.get(0))?,
                db.query_row("SELECT json_extract(payload_json,'$.nativeThreadRef.nativeId') FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1", [tid], |r| r.get(0))?,
                db.query_row("SELECT json_extract(payload_json,'$.nativeThreadRef.strength') FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1", [tid], |r| r.get(0))?,
            ))
        })?;
        assert_eq!(st2, "completed", "{tid} recovery turn did not complete");
        assert_eq!(strength, "strong", "{tid} new native ref not strong");
        assert_ne!(new_ref, old_ref, "{tid} did not replace stale native ref");
        let ho: Value = serde_json::from_str(&ho_raw)?;
        assert_eq!(ho["status"], "ready", "{tid} handoff status must be ready: {ho}");
        assert!(ho.get("delivery").is_none(), "{tid} handoff must omit null delivery: {ho}");
        let from_ord = ho["coveredRunOrdinals"]["from"].as_i64().unwrap_or(0);
        let to_ord = ho["coveredRunOrdinals"]["to"].as_i64().unwrap_or(0);
        assert!(from_ord >= 1 && to_ord >= from_ord, "{tid} invalid coveredRunOrdinals: {ho}");
        let ti: Value = serde_json::from_str(&ti_raw)?;
        assert_eq!(ti["contextHandoffId"], ho["id"], "{tid} handoff item missing contextHandoffId: {ti}");
        assert!(ti.get("handoffId").is_none(), "{tid} handoff item still emitted legacy handoffId: {ti}");
        Ok(new_ref)
    };

    // Part A: Post-running() stale resume self-healing across all 11 drivers.
    for entry in MATRIX_DRIVERS.iter().filter(|e| e.instance != "opencode-v1") {
        let tid = format!("t-heal-{}", entry.instance);
        create_thread(&sink, &format!("cr-{tid}"), &tid, entry.instance, "full-access", &mut sec)?;
        if entry.instance != "muse" {
            std::fs::write(&postrun_flag, "1")?;
        }
        run_turn(rt, (&format!("r1-{tid}"), &tid, &format!("m1-{tid}")), "seed history", (entry.instance, entry.model), &mut sec).await?;
        let old_ref: String = kernel.read(|db| {
            Ok(db.query_row("SELECT json_extract(payload_json,'$.nativeThreadRef.nativeId') FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1", [&tid], |r| r.get(0))?)
        })?;
        if entry.instance == "muse" {
            std::fs::write(&postrun_flag, "1")?;
        }
        let r2_cid = format!("r2-{tid}");
        run_turn(rt, (&r2_cid, &tid, &format!("m2-{tid}")), "continue after stale", (entry.instance, entry.model), &mut sec).await?;
        let _fresh = assert_healed_run(&tid, &format!("run:{r2_cid}"), &old_ref)?;
        let r3_cid = format!("r3-{tid}");
        run_turn(rt, (&r3_cid, &tid, &format!("m3-{tid}")), "third turn on fresh session", (entry.instance, entry.model), &mut sec).await?;
        assert_eq!(run_status(&kernel, &tid, &format!("run:{r3_cid}"))?, "completed");
    }

    // Part B: OpenCode v1 permission switch mismatch (full-access -> approval-required, PATCH 405 -> fresh session).
    let tid = "t-heal-opencode-v1-perm";
    create_thread(&sink, "cr-v1p", tid, "opencode-v1", "full-access", &mut sec)?;
    run_turn(rt, ("v1p-r1", tid, "v1p-m1"), "turn1 full access", ("opencode-v1", "openai/gpt-5.4"), &mut sec).await?;
    let old_ref: String = kernel.read(|db| {
        Ok(db.query_row("SELECT json_extract(payload_json,'$.nativeThreadRef.nativeId') FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1", [tid], |r| r.get(0))?)
    })?;
    sec += 1;
    sink.decide_and_commit(env_cmd("v1p-rm", tid, "thread.runtime-mode.set", json!({"runtimeMode":"approval-required"}), sec))?;
    run_turn(rt, ("v1p-r2", tid, "v1p-m2"), "turn2 restricted", ("opencode-v1", "openai/gpt-5.4"), &mut sec).await?;
    let _fresh = assert_healed_run(tid, "run:v1p-r2", &old_ref)?;
    run_turn(rt, ("v1p-r3", tid, "v1p-m3"), "turn3 on restricted session", ("opencode-v1", "openai/gpt-5.4"), &mut sec).await?;
    assert_eq!(run_status(&kernel, tid, "run:v1p-r3")?, "completed");

    svc.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn matrix_04_sub_200ms_stop_cancellation_startup_and_streaming() -> TestResult {
    let sb = Sandbox::new("m04-cancel")?;
    let log = sb.0.join("fake.log");
    let hold_hs = sb.0.join("hold_hs.flag");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let ready_addr = listener.local_addr()?.to_string();
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let svc = start_matrix_service(
        &sink,
        &sb.0,
        &log,
        &[
            ("COOP_FAKE_HOLD_HANDSHAKE", &hold_hs.to_string_lossy()),
            ("COOP_FAKE_READY_ADDR", &ready_addr),
        ],
    )?;
    let mut sec = 1u32;

    // Cover every protocol family: Codex, Claude, OpenCode v2, Cursor, Pi, Muse, ACP.
    let cancel_targets = [
        ("codex", "gpt-5.4", true),
        ("claudeAgent", "claude-sonnet-4-6", false),
        ("opencode", "openai/gpt-5.4", true),
        ("cursor", "sonnet-4.5", true),
        ("pi", "claude-sonnet-4", true),
        ("muse", "muse-1", true),
        ("antigravity", "gemini-2.5-pro", true),
    ];

    for (inst, model, check_stream_ev) in cancel_targets {
        // (1) Cancel during startup/handshake.
        let tid_hs = format!("t-stop-hs-{inst}");
        create_thread(&sink, &format!("cr-{tid_hs}"), &tid_hs, inst, "full-access", &mut sec)?;
        std::fs::write(&hold_hs, "1")?;
        let cid_hs = format!("hs-{inst}");
        let commit = dispatch_msg(&sink, (&cid_hs, &tid_hs, &format!("m-{tid_hs}")), "startup cancel", (inst, model), json!([]), &mut sec)?;
        svc.submit(&commit, &sb.0)?;
        let (_pid, conn) = accept_ready_conn(&listener).await
            .map_err(|err| format!("{inst} startup signal: {err}"))?;
        let t0 = Instant::now();
        if inst == "codex" {
            sec += 1;
            sink.decide_and_commit(env_cmd(&format!("stop-{cid_hs}"), &tid_hs, "thread.stop", json!({}), sec))?;
        }
        svc.interrupt(&tid_hs, &format!("run:{cid_hs}"));
        svc.drain().await?;
        let elapsed = t0.elapsed();
        assert!(elapsed < Duration::from_millis(200), "{inst} startup cancel took {elapsed:?} (>= 200ms)");
        assert_eq!(run_status(&kernel, &tid_hs, &format!("run:{cid_hs}"))?, "interrupted", "{inst} startup cancel status");
        assert_conn_closed_on_reap(conn).await?;

        // (2) Cancel during active streaming.
        let tid_st = format!("t-stop-st-{inst}");
        create_thread(&sink, &format!("cr-{tid_st}"), &tid_st, inst, "full-access", &mut sec)?;
        let mut rx = sink.subscribe_thread(&tid_st);
        let cid_st = format!("st-{inst}");
        let commit = dispatch_msg(&sink, (&cid_st, &tid_st, &format!("m-{tid_st}")), "[HOLD_STREAM] live", (inst, model), json!([]), &mut sec)?;
        svc.submit(&commit, &sb.0)?;
        let (_pid, conn) = accept_ready_conn(&listener).await
            .map_err(|err| format!("{inst} stream startup signal: {err}"))?;
        if check_stream_ev {
            wait_streaming(&mut rx, &tid_st).await
                .map_err(|err| format!("{inst} first streaming message: {err}"))?;
        }
        let t0 = Instant::now();
        svc.interrupt(&tid_st, &format!("run:{cid_st}"));
        svc.drain().await?;
        let elapsed = t0.elapsed();
        assert!(elapsed < Duration::from_millis(200), "{inst} stream cancel took {elapsed:?} (>= 200ms)");
        assert_eq!(run_status(&kernel, &tid_st, &format!("run:{cid_st}"))?, "interrupted", "{inst} stream cancel status");
        let stuck: i64 = kernel.read(|db| {
            Ok(db.query_row("SELECT count(*) FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND streaming=1", [&tid_st], |r| r.get(0))?)
        })?;
        assert_eq!(stuck, 0, "{inst} left streaming=1 message after cancel");
        assert_conn_closed_on_reap(conn).await?;
    }
    svc.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn matrix_05_cross_provider_handoff_aba_no_duplicate_model_switch() -> TestResult {
    let sb = Sandbox::new("m05-aba")?;
    let log = sb.0.join("fake.log");
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let svc = start_matrix_service(&sink, &sb.0, &log, &[])?;
    let rt = (&sink, &svc, sb.0.as_path());
    let mut sec = 1u32;

    let chains: &[(&str, &[(&str, &str)])] = &[
        ("t-aba-1", &[("codex", "gpt-5.4"), ("claudeAgent", "claude-sonnet-4-6"), ("codex", "gpt-5.4")]),
        ("t-aba-2", &[("opencode", "openai/gpt-5.4"), ("cursor", "sonnet-4.5"), ("opencode", "openai/gpt-5.4")]),
        ("t-aba-3", &[("pi", "claude-sonnet-4"), ("antigravity", "gemini-2.5-pro"), ("pi", "claude-sonnet-4")]),
        ("t-aba-4", &[("muse", "muse-1"), ("kiro", "claude-sonnet-4"), ("grok", "grok-3"), ("fx", "fx-1"), ("acpRegistry", "gemini-2.5-pro"), ("muse", "muse-1")]),
    ];

    for (tid, steps) in chains {
        create_thread(&sink, &format!("cr-{tid}"), tid, steps[0].0, "full-access", &mut sec)?;
        let mut first_pt = String::new();
        for (idx, (inst, model)) in steps.iter().enumerate() {
            if idx > 0 && (*tid == "t-aba-1" || *tid == "t-aba-2") {
                sec += 1;
                sink.decide_and_commit(env_cmd(
                    &format!("sw-{tid}-{idx}"),
                    tid,
                    "provider.switch",
                    json!({"modelSelection":{"instanceId":inst,"model":model}}),
                    sec,
                ))?;
            }
            let cid = format!("turn-{tid}-{idx}");
            let commit = run_turn(rt, (&cid, tid, &format!("msg-{tid}-{idx}")), &format!("step {idx}"), (inst, model), &mut sec).await?;
            let run_ev = commit.events.iter().find(|e| e.event.event_type == "run.created").ok_or("missing run.created")?;
            let pt_id = run_ev.event.payload["providerThreadId"].as_str().ok_or("missing pt")?.to_owned();
            if idx == 0 {
                first_pt = pt_id;
            } else {
                let ho_ev = commit.events.iter().find(|e| e.event.event_type == "context-handoff.updated").ok_or("missing context-handoff.updated")?;
                let user_ev = commit.events.iter().find(|e| e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "user_message").ok_or("missing user_message")?;
                assert!(
                    user_ev.event.payload.get("modelSwitch").is_none_or(Value::is_null),
                    "{tid} step {idx} attached duplicate modelSwitch on cross-provider handoff: {}",
                    user_ev.event.payload
                );
                if idx == steps.len() - 1 {
                    assert_eq!(pt_id, first_pt, "{tid} returning to A did not reuse providerThreadId");
                    assert_eq!(ho_ev.event.payload["strategy"], "delta_since_target_last_seen");
                }
            }
            assert_eq!(run_status(&kernel, tid, &format!("run:{cid}"))?, "completed");
        }
    }
    svc.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn matrix_06_export_golden_wire_bundle() -> TestResult {
    let sb = Sandbox::new("m06-golden")?;
    let log = sb.0.join("fake.log");
    let postrun_flag = sb.0.join("postrun.flag");
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let ready_addr = listener.local_addr()?.to_string();
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let published = sink.subscribe_all();
    let svc = start_matrix_service(
        &sink,
        &sb.0,
        &log,
        &[
            ("COOP_FAKE_POSTRUN_ONCE", &postrun_flag.to_string_lossy()),
            ("COOP_FAKE_READY_ADDR", &ready_addr),
        ],
    )?;
    let rt = (&sink, &svc, sb.0.as_path());
    let mut sec = 1u32;
    let mut thread_ids = Vec::new();

    // 1) Same-thread cross-provider handoff (codex -> claudeAgent -> codex).
    let t_ho = "t-golden-handoff";
    create_thread(&sink, "g-cr-ho", t_ho, "codex", "full-access", &mut sec)?;
    run_turn(rt, ("g-ho-1", t_ho, "gm-ho-1"), "round 1 codex", ("codex", "gpt-5.4"), &mut sec).await?;
    run_turn(rt, ("g-ho-2", t_ho, "gm-ho-2"), "round 2 claude", ("claudeAgent", "claude-sonnet-4-6"), &mut sec).await?;
    run_turn(rt, ("g-ho-3", t_ho, "gm-ho-3"), "round 3 back codex", ("codex", "gpt-5.4"), &mut sec).await?;
    thread_ids.push(t_ho.to_owned());

    // 2) Recovery handoff (post-running stale resume on antigravity).
    let t_rec = "t-golden-recovery";
    create_thread(&sink, "g-cr-rec", t_rec, "antigravity", "approval-required", &mut sec)?;
    std::fs::write(&postrun_flag, "1")?;
    run_turn(rt, ("g-rec-1", t_rec, "gm-rec-1"), "[STOP_REASON:max_tokens] seed", ("antigravity", "gemini-2.5-pro"), &mut sec).await?;
    run_turn(rt, ("g-rec-2", t_rec, "gm-rec-2"), "recover fresh", ("antigravity", "gemini-2.5-pro"), &mut sec).await?;
    thread_ids.push(t_rec.to_owned());

    // 3) Fork / transfer (`thread.fork` from t-golden-handoff run 1).
    let t_fork = "t-golden-fork";
    sec += 1;
    sink.decide_and_commit(env_cmd(
        "g-fork-1",
        t_fork,
        "thread.fork",
        json!({
            "sourceThreadId": t_ho,
            "targetThreadId": t_fork,
            "sourcePoint": {"type": "run", "runId": "run:g-ho-1"},
            "title": "Golden Fork",
            "createdBy": "user",
            "creationSource": "web"
        }),
        sec,
    ))?;
    thread_ids.push(t_fork.to_owned());

    // 4) Delegation spawn (`delegated_task.request` while parent active).
    let t_del = "t-golden-delegation";
    create_thread(&sink, "g-cr-del", t_del, "codex", "full-access", &mut sec)?;
    let mut rx_del = sink.subscribe_thread(t_del);
    let parent_c = dispatch_msg(&sink, ("g-del-p1", t_del, "gm-del-p1"), "[HOLD_STREAM] parent", ("codex", "gpt-5.4"), json!([]), &mut sec)?;
    svc.submit(&parent_c, &sb.0)?;
    let (_pid, conn) = accept_ready_conn(&listener).await?;
    wait_streaming(&mut rx_del, t_del).await?;
    sec += 1;
    let sub_c = sink.decide_and_commit(env_cmd(
        "g-del-sub1",
        t_del,
        "delegated_task.request",
        json!({
            "parentRunId": "run:g-del-p1",
            "parentNodeId": "node:g-del-p1",
            "task": "child work",
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "creationSource": "mcp",
            "modelSelection": {"instanceId": "claudeAgent", "model": "claude-sonnet-4-6"}
        }),
        sec,
    ))?;
    let child_tid = sub_c.events.iter().find(|e| e.event.event_type == "thread.created").ok_or("missing child")?.event.base.thread_id.clone();
    svc.submit(&sub_c, &sb.0)?;
    svc.interrupt(t_del, "run:g-del-p1");
    svc.drain().await?;
    assert_conn_closed_on_reap(conn).await?;
    thread_ids.push(t_del.to_owned());
    thread_ids.push(child_tid);

    // 5) Upstream error with secret redaction + OpenCode v2.6.6 & Cursor/Pi/Muse turns.
    for (tid, inst, model, prompt) in [
        ("t-golden-error", "cursor", "sonnet-4.5", "[ERROR_SECRET] boom"),
        ("t-golden-oc2", "opencode", "openai/gpt-5.4", "v2.6.6 streaming"),
        ("t-golden-pi", "pi", "claude-sonnet-4", "pi streaming"),
        ("t-golden-muse", "muse", "muse-1", "muse streaming"),
    ] {
        create_thread(&sink, &format!("g-cr-{tid}"), tid, inst, "full-access", &mut sec)?;
        run_turn(rt, (&format!("g-r-{tid}"), tid, &format!("gm-{tid}")), prompt, (inst, model), &mut sec).await?;
        thread_ids.push(tid.to_owned());
    }

    let mut snapshots = Vec::new();
    for tid in &thread_ids {
        snapshots.push(golden_export::hydrate_wire_snapshot(&kernel, tid)?);
    }
    let live_events = golden_export::load_all_live_events(&kernel, published)?;
    let (poisoned_snap, poisoned_live, poisoned_detail) = golden_export::build_poisoned_legacy_golden()?;
    let bundle = json!({
        "snapshots": snapshots,
        "liveEvents": live_events,
        "poisonedSnapshots": [poisoned_snap],
        "poisonedLiveEvents": poisoned_live,
        "poisonedDetailItems": [poisoned_detail],
    });
    let out_path = std::env::var_os("COOP_GOLDEN_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| sb.0.join("golden_bundle.json"));
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out_path, serde_json::to_vec_pretty(&bundle)?)?;
    svc.shutdown().await;
    Ok(())
}
