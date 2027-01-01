//! Phase 5 chaos stress suite: 24-round cross-provider handoff & /clear isolation,
//! concurrent Steer / boundary fallback / cascade Stop, and destructive chaos fault injection.
use std::{collections::HashMap, path::{Path, PathBuf}, process::Command, sync::{Arc, OnceLock}};
use coop_contracts::OrchestrationCommand;
use coop_orchestrator::{ClaimPlanOptions, CommandEnvelope, OutboxDecision, OutboxEffectType, OutboxStatus};
use coop_server_runtime::provider_execution::programs::{Program, Programs};
use coop_server_runtime::{CommitCommandResult, EventSink, OutboxStore, ProviderExecution, RuntimeError, SequencedEvent};
use coop_sqlite::SqliteKernel;
use serde_json::{Value, json};
use tokio::sync::broadcast;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn sandbox_root() -> PathBuf {
    std::env::temp_dir().join("coop-stress-03")
}

struct Sandbox(PathBuf);
impl Sandbox {
    fn new(name: &str) -> TestResult<Self> {
        let dir = sandbox_root().join(format!("{name}-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for Sandbox { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }
struct FakeBins { codex: PathBuf, claude: PathBuf, opencode: PathBuf }

fn fake_bins() -> TestResult<&'static FakeBins> {
    static BINS: OnceLock<Result<FakeBins, String>> = OnceLock::new();
    let res = BINS.get_or_init(|| {
        let dir = sandbox_root().join("bin");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let src = dir.join("fake_provider.rs");
        std::fs::write(&src, format!("{FAKE_CODEX_CLAUDE_SRC}{FAKE_OPENCODE_MAIN_SRC}")).map_err(|e| e.to_string())?;
        let sfx = std::env::consts::EXE_SUFFIX;
        let (codex, claude, opencode) = (dir.join(format!("codex{sfx}")), dir.join(format!("claude{sfx}")), dir.join(format!("opencode{sfx}")));
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let st = Command::new(rustc).current_dir(&dir).args(["--edition", "2024"]).arg(&src).arg("-o").arg(&codex).status().map_err(|e| e.to_string())?;
        if !st.success() { return Err(format!("rustc failed: {st}")); }
        std::fs::copy(&codex, &claude).map_err(|e| e.to_string())?;
        std::fs::copy(&codex, &opencode).map_err(|e| e.to_string())?;
        Ok(FakeBins { codex, claude, opencode })
    });
    res.as_ref().map_err(|msg| msg.clone().into())
}

fn env_cmd(id: &str, tid: &str, ty: &str, fields: Value, sec: u32) -> CommandEnvelope {
    CommandEnvelope {
        command_id: id.into(), thread_id: tid.into(),
        command: OrchestrationCommand { command_type: ty.into(), fields: fields.as_object().cloned().unwrap_or_default() },
        occurred_at: format!("2025-06-01T00:{:02}:{:02}.000Z", sec / 60, sec % 60),
        existing_receipt: None, max_runtime_mode_ceiling: None, parent_read_only: false,
    }
}

fn start_service(sink: &EventSink, log: &Path, extra: &[(&str, &str)]) -> TestResult<ProviderExecution> {
    let bins = fake_bins()?;
    let env_for = |driver: &str| {
        let mut v = vec![("COOP_FAKE_DRIVER".into(), driver.into()), ("COOP_FAKE_LOG".into(), log.to_string_lossy().into_owned())];
        v.extend(extra.iter().map(|(k, val)| ((*k).into(), (*val).into())));
        v
    };
    let programs = Programs::from([
        ("codex".into(), Program { driver: "codex", path: bins.codex.clone(), args: vec![], auth_method: None, environment: env_for("codex") }),
        ("claudeAgent".into(), Program { driver: "claudeAgent", path: bins.claude.clone(), args: vec![], auth_method: None, environment: env_for("claudeAgent") }),
        ("opencode".into(), Program { driver: "opencode", path: bins.opencode.clone(), args: vec![], auth_method: None, environment: env_for("opencode") }),
    ]);
    Ok(ProviderExecution::start_configured(sink.clone(), Some(bins.codex.clone()), Some(bins.claude.clone()), Default::default(), None, programs)?)
}

fn create_thread(sink: &EventSink, cid: &str, tid: &str, inst: &str, mode: &str, sec: &mut u32) -> TestResult {
    *sec += 1;
    sink.decide_and_commit(env_cmd(cid, tid, "thread.create",
        json!({"projectId":"p1","title":tid,"providerInstanceId":inst,"runtimeMode":mode,"interactionMode":"default"}), *sec))?;
    Ok(())
}

fn dispatch_msg(sink: &EventSink, ids: (&str, &str, &str), text: &str, sel: (&str, &str), sec: &mut u32) -> TestResult<CommitCommandResult> {
    *sec += 1;
    Ok(sink.decide_and_commit(env_cmd(ids.0, ids.1, "message.dispatch",
        json!({"messageId":ids.2,"text":text,"attachments":[],"modelSelection":{"instanceId":sel.0,"model":sel.1},"dispatchMode":{"type":"start_immediately"}}), *sec))?)
}

async fn run_turn(rt: (&EventSink, &ProviderExecution, &Path), ids: (&str, &str, &str), text: &str, sel: (&str, &str), sec: &mut u32) -> TestResult {
    let commit = dispatch_msg(rt.0, ids, text, sel, sec)?;
    rt.1.submit(&commit, rt.2)?;
    rt.1.drain().await?;
    Ok(())
}

fn run_status(kernel: &SqliteKernel, tid: &str, run_id: &str) -> TestResult<String> {
    Ok(kernel.read(|db| Ok(db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2", (tid, run_id), |r| r.get(0))?))?)
}

async fn wait_streaming(rx: &mut broadcast::Receiver<Arc<SequencedEvent>>, tid: &str) -> TestResult {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await? {
            Ok(ev) if ev.event.event_type == "message.updated" && ev.event.base.thread_id == tid && ev.event.payload["streaming"] == true => return Ok(()),
            Ok(ev) if ev.event.base.thread_id == tid && ev.event.event_type.starts_with("run.")
                && ev.event.payload["status"] == "failed" => {
                return Err(format!("provider failed before first output on {tid}").into());
            }
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

const FAKE_CODEX_CLAUDE_SRC: &str = r##"
use std::{fs::{self, OpenOptions}, io::{self, BufRead, Read, Write}, net::TcpListener, sync::{Arc, Mutex, mpsc}};
fn log_line(entry: &str) { if let Ok(p) = std::env::var("COOP_FAKE_LOG") && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) { let _ = writeln!(f, "{entry}"); } }
fn emit(out: &mut io::Stdout, s: &str) { let _ = writeln!(out, "{s}"); let _ = out.flush(); }
fn next_id(prefix: &str) -> String {
    if let Ok(p) = std::env::var("COOP_FAKE_CORRUPT_ONCE") && fs::remove_file(&p).is_ok() { return format!("corrupt-{prefix}-1"); }
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    format!("{prefix}-s-{}-{n}", std::process::id())
}
fn json_str_field(line: &str, key: &str) -> Option<String> {
    let rest = line.split(&format!("\"{key}\":\"")).nth(1)?;
    let (mut out, mut esc) = (String::new(), false);
    for ch in rest.chars() { if esc { out.push(ch); esc = false; } else if ch == '\\' { esc = true; } else if ch == '"' { return Some(out); } else { out.push(ch); } }
    None
}
fn json_u64_field(line: &str, key: &str) -> Option<u64> {
    line.split(&format!("\"{key}\":")).nth(1)?.trim_start().chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().ok()
}
fn run_codex() {
    let stdin = io::stdin(); let mut lines = stdin.lock().lines(); let mut out = io::stdout();
    let Some(Ok(_)) = lines.next() else { return };
    emit(&mut out, r#"{"id":1,"result":{}}"#);
    let (Some(Ok(_)), Some(Ok(open))) = (lines.next(), lines.next()) else { return };
    let resumed = open.contains("\"thread/resume\"");
    let tid = if resumed {
        let id = json_str_field(&open, "threadId").unwrap_or_default();
        if id.starts_with("corrupt-") { log_line(&format!("codex|resume_rejected|{id}")); emit(&mut out, r#"{"id":2,"error":{"code":-32000,"message":"corrupt ref"}}"#); return; }
        id
    } else { next_id("codex") };
    emit(&mut out, &format!(r#"{{"id":2,"result":{{"thread":{{"id":"{tid}"}}}}}}"#));
    let Some(Ok(turn)) = lines.next() else { return };
    log_line(&format!("codex|turn|resumed={resumed}|tid={tid}|raw={turn}"));
    if turn.contains("[CRASH_137]") { std::process::exit(137); }
    if turn.contains("[MALFORMED_HANDSHAKE]") { let _ = write!(out, r#"{{"id":3,"res"#); let _ = out.flush(); std::process::exit(1); }
    emit(&mut out, r#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#);
    if turn.contains("[MALFORMED_STREAM]") {
        emit(&mut out, &format!(r#"{{"method":"item/agentMessage/delta","params":{{"threadId":"{tid}","turnId":"turn-1","itemId":"m1","delta":"partial"}}}}"#));
        let _ = write!(out, r#"{{"method":"item/agentMessage/delta","params":{{"broken"#); let _ = out.flush(); std::process::exit(1);
    }
    if turn.contains("[HOLD_UNTIL_STOP]") {
        emit(&mut out, &format!(r#"{{"method":"item/agentMessage/delta","params":{{"threadId":"{tid}","turnId":"turn-1","itemId":"m1","delta":"holding-live"}}}}"#));
        for l in lines.flatten() { if l.contains("\"turn/interrupt\"") { emit(&mut out, &format!(r#"{{"method":"turn/completed","params":{{"threadId":"{tid}","turn":{{"id":"turn-1","status":"interrupted"}}}}}}"#)); return; } }
        return;
    }
    if turn.contains("[HOLD_UNTIL_STEERS:2]") || turn.contains("[END_BEFORE_STEER_ACK]") || turn.contains("[REFUSE_STEER]") {
        let need = if turn.contains("[HOLD_UNTIL_STEERS:2]") { 2 } else { 1 };
        emit(&mut out, &format!(r#"{{"method":"item/agentMessage/delta","params":{{"threadId":"{tid}","turnId":"turn-1","itemId":"m1","delta":"streaming-live"}}}}"#));
        let mut seen = 0usize;
        for l in lines.flatten() {
            if l.contains("\"turn/steer\"") {
                seen += 1; log_line(&format!("codex|steer|{seen}|raw={l}"));
                let rid = json_u64_field(&l, "id").unwrap_or(4);
                if turn.contains("[END_BEFORE_STEER_ACK]") { break; }
                if turn.contains("[REFUSE_STEER]") { emit(&mut out, &format!(r#"{{"id":{rid},"error":{{"code":-1,"message":"turn ending"}}}}"#)); break; }
                emit(&mut out, &format!(r#"{{"id":{rid},"result":{{"turnId":"turn-1"}}}}"#));
                if seen >= need { break; }
            }
        }
    }
    emit(&mut out, &format!(r#"{{"method":"item/completed","params":{{"threadId":"{tid}","turnId":"turn-1","item":{{"id":"m1","type":"agentMessage","text":"codex-ok:{tid}"}}}}}}"#));
    emit(&mut out, &format!(r#"{{"method":"turn/completed","params":{{"threadId":"{tid}","turn":{{"id":"turn-1","status":"completed"}}}}}}"#));
}
"##;

const FAKE_OPENCODE_MAIN_SRC: &str = r##"
fn run_claude() {
    let args: Vec<String> = std::env::args().collect();
    let resume_id = args.windows(2).find(|w| w[0] == "--resume").map(|w| w[1].clone());
    if let Some(ref rid) = resume_id && rid.starts_with("corrupt-") { log_line(&format!("claude|resume_rejected|{rid}")); std::process::exit(1); }
    let stdin = io::stdin(); let mut lines = stdin.lock().lines(); let mut out = io::stdout();
    let Some(Ok(init)) = lines.next() else { return };
    let req_id = json_str_field(&init, "request_id").unwrap_or_else(|| "init".into());
    emit(&mut out, &format!(r#"{{"type":"control_response","response":{{"request_id":"{req_id}","subtype":"success","response":{{}}}}}}"#));
    let Some(Ok(user)) = lines.next() else { return };
    let (resumed, sid) = (resume_id.is_some(), resume_id.unwrap_or_else(|| next_id("claude")));
    log_line(&format!("claude|turn|resumed={resumed}|sid={sid}|raw={user}"));
    if user.contains("[CRASH_137]") { std::process::exit(137); }
    if user.contains("[MALFORMED_HANDSHAKE]") { let _ = write!(out, r#"{{"type":"system","brok"#); let _ = out.flush(); std::process::exit(1); }
    emit(&mut out, &format!(r#"{{"type":"system","subtype":"init","session_id":"{sid}"}}"#));
    if user.contains("[MALFORMED_STREAM]") {
        emit(&mut out, r#"{"type":"assistant","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"partial"}]}}"#);
        let _ = write!(out, r#"{{"type":"assistant","brok"#); let _ = out.flush(); std::process::exit(1);
    }
    emit(&mut out, &format!(r#"{{"type":"assistant","message":{{"id":"m1","role":"assistant","content":[{{"type":"text","text":"claude-ok:{sid}"}}]}}}}"#));
    emit(&mut out, &format!(r#"{{"type":"result","subtype":"success","session_id":"{sid}"}}"#));
}
fn read_http(s: &mut std::net::TcpStream) -> Option<(String, String, String)> {
    let (mut buf, mut tmp) = (Vec::new(), [0u8; 4096]);
    let end = loop { let n = s.read(&mut tmp).ok()?; if n == 0 { return None; } buf.extend_from_slice(&tmp[..n]); if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") { break p + 4; } };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned(); let mut ls = head.lines(); let mut parts = ls.next()?.split_whitespace();
    let (method, path) = (parts.next()?.to_owned(), parts.next()?.split('?').next()?.to_owned());
    let clen = ls.find_map(|l| l.split_once(':').filter(|(k, _)| k.trim().eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse::<usize>().ok())).unwrap_or(0);
    while buf.len() < end + clen { let n = s.read(&mut tmp).ok()?; if n == 0 { break; } buf.extend_from_slice(&tmp[..n]); }
    Some((method, path, String::from_utf8_lossy(&buf[end..(end + clen).min(buf.len())]).into_owned()))
}
fn write_json(s: &mut std::net::TcpStream, status: &str, body: &str) {
    let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes());
    let _ = s.flush();
}
fn run_opencode() {
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else { std::process::exit(1); };
    let Ok(addr) = listener.local_addr() else { std::process::exit(1); };
    emit(&mut io::stdout(), &format!("opencode server listening on http://127.0.0.1:{}", addr.port()));
    let (tx, rx) = mpsc::channel::<String>(); let (rx, tx) = (Arc::new(Mutex::new(Some(rx))), Arc::new(Mutex::new(tx)));
    for stream in listener.incoming().flatten() {
        let (rx, tx) = (Arc::clone(&rx), Arc::clone(&tx));
        std::thread::spawn(move || {
            let mut s = stream; let Some((method, path, body)) = read_http(&mut s) else { return };
            if path == "/api/info" { write_json(&mut s, "200 OK", r#"{"version":"2.0.0"}"#); }
            else if method == "POST" && path == "/api/session" { write_json(&mut s, "200 OK", &format!(r#"{{"data":{{"id":"{}"}}}}"#, next_id("oc"))); }
            else if method == "GET" && path == "/api/event" {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n"); let _ = s.flush();
                if let Some(r) = rx.lock().ok().and_then(|mut g| g.take()) && let Ok(sid) = r.recv() {
                    let evs = format!("data: {{\"type\":\"session.execution.started\",\"data\":{{\"sessionID\":\"{sid}\",\"executionID\":\"ex1\"}}}}\n\ndata: {{\"type\":\"session.text.delta\",\"data\":{{\"sessionID\":\"{sid}\",\"executionID\":\"ex1\",\"assistantMessageID\":\"m1\",\"ordinal\":0,\"delta\":\"oc-ok:{sid}\"}}}}\n\ndata: {{\"type\":\"session.text.ended\",\"data\":{{\"sessionID\":\"{sid}\",\"executionID\":\"ex1\",\"assistantMessageID\":\"m1\",\"ordinal\":0,\"text\":\"oc-ok:{sid}\"}}}}\n\ndata: {{\"type\":\"session.execution.succeeded\",\"data\":{{\"sessionID\":\"{sid}\",\"executionID\":\"ex1\"}}}}\n\n");
                    let _ = s.write_all(evs.as_bytes()); let _ = s.flush(); let _ = r.recv();
                }
            } else if method == "POST" && path.ends_with("/prompt") {
                let sid = path.trim_start_matches("/api/session/").trim_end_matches("/prompt").to_owned();
                log_line(&format!("opencode|turn|sid={sid}|raw={body}"));
                if let Ok(sender) = tx.lock() { let _ = sender.send(sid); }
                write_json(&mut s, "200 OK", "{}");
            } else if method == "GET" && path.starts_with("/api/session/") {
                let sid = path.trim_start_matches("/api/session/");
                if sid.starts_with("corrupt-") { write_json(&mut s, "404 Not Found", r#"{"error":"missing"}"#); } else { write_json(&mut s, "200 OK", &format!(r#"{{"data":{{"id":"{sid}"}}}}"#)); }
            } else { write_json(&mut s, "200 OK", r#"{"interrupted":true}"#); }
        });
    }
}
fn main() {
    if let Ok(p) = std::env::var("COOP_FAKE_CRASH_ONCE") && fs::remove_file(&p).is_ok() { std::process::exit(137); }
    match std::env::var("COOP_FAKE_DRIVER").as_deref() { Ok("claudeAgent") => run_claude(), Ok("opencode") => run_opencode(), _ => run_codex() }
}
"##;

#[tokio::test]
async fn stress_01_multi_round_cross_provider_handoff_and_clear_isolation() -> TestResult {
    let sb = Sandbox::new("s01-handoff")?;
    let log = sb.0.join("fake.log");
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let svc = start_service(&sink, &log, &[])?;
    let (tid, mut sec) = ("t-switch", 1u32);
    create_thread(&sink, "c-create", tid, "codex", "approval-required", &mut sec)?;
    let cycle = [
        ("codex", "gpt-5.4", "gpt-5.4-mini"),
        ("claudeAgent", "claude-sonnet-4-6", "claude-opus-4-6"),
        ("opencode", "openai/gpt-5.4", "anthropic/claude-sonnet-4"),
    ];
    let modes = ["approval-required", "auto", "full-access"];
    let (mut pre_codex_pt, mut post_codex_pt) = (String::new(), String::new());
    let (mut handoffs, mut deltas) = (0usize, 0usize);

    for round in 1usize..=24 {
        let is_clear = round == 19;
        let (inst, ma, mb) = cycle[if is_clear { 0 } else { (round - 1) % 3 }];
        let model = if round % 2 == 0 { ma } else { mb };
        if round > 1 && !is_clear {
            if round % 3 == 2 {
                sec += 1;
                sink.decide_and_commit(env_cmd(&format!("ms-same-{round}"), tid, "thread.model-selection.set",
                    json!({"modelSelection":{"instanceId":cycle[(round-2)%3].0,"model":cycle[(round-2)%3].2}}), sec))?;
                sec += 1;
                sink.decide_and_commit(env_cmd(&format!("ms-cross-{round}"), tid, "thread.model-selection.set",
                    json!({"modelSelection":{"instanceId":inst,"model":model}}), sec))?;
            } else {
                sec += 1;
                sink.decide_and_commit(env_cmd(&format!("ps-{round}"), tid, "provider.switch",
                    json!({"modelSelection":{"instanceId":inst,"model":model}}), sec))?;
            }
            sec += 1;
            sink.decide_and_commit(env_cmd(&format!("rm-{round}"), tid, "thread.runtime-mode.set", json!({"runtimeMode":modes[round % 3]}), sec))?;
        }
        let text = if is_clear { "POST_CLEAR_ANCHOR_7744 fresh" } else if round == 1 { "PRE_CLEAR_LEAK_GUARD_9911 init" } else { "continue" };
        let mut fields = json!({"messageId":format!("msg-{round}"),"text":text,"attachments":[],"modelSelection":{"instanceId":inst,"model":model},"dispatchMode":{"type":"start_immediately"}});
        if is_clear { fields["freshContext"] = json!(true); }
        sec += 1;
        let commit = sink.decide_and_commit(env_cmd(&format!("m-{round}"), tid, "message.dispatch", fields, sec))?;
        let run_ev = commit.events.iter().find(|e| e.event.event_type == "run.created").ok_or("missing run")?;
        let pt_id = run_ev.event.payload["providerThreadId"].as_str().ok_or("missing pt")?.to_owned();
        if round == 1 { pre_codex_pt = pt_id.clone(); }
        if is_clear { post_codex_pt = pt_id.clone(); assert_ne!(post_codex_pt, pre_codex_pt); }
        if round > 1 && !is_clear {
            let ho_item = commit.events.iter().find(|e| e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "handoff").ok_or("missing handoff item")?;
            let usr_item = commit.events.iter().find(|e| e.event.event_type == "turn-item.updated" && e.event.payload["type"] == "user_message").ok_or("missing user item")?;
            assert!(ho_item.event.payload["ordinal"].as_i64() < usr_item.event.payload["ordinal"].as_i64());
            let ho_ev = commit.events.iter().find(|e| e.event.event_type == "context-handoff.updated").ok_or("missing handoff event")?;
            let summary = ho_ev.event.payload["summaryText"].as_str().unwrap_or_default();
            handoffs += 1;
            if round == 2 { assert!(summary.contains("cargo test") && summary.contains("src/engine.rs") && summary.contains("codex-ok:")); }
            if inst == "codex" && round > 3 && round < 19 {
                assert_eq!(pt_id, pre_codex_pt);
                assert_eq!(ho_ev.event.payload["strategy"], "delta_since_target_last_seen");
                deltas += 1;
            }
            if round > 19 {
                assert!(!summary.contains("PRE_CLEAR_LEAK_GUARD_9911"));
                if round == 20 { assert!(summary.contains("POST_CLEAR_ANCHOR_7744")); }
                if inst == "codex" {
                    assert_eq!(pt_id, post_codex_pt);
                    assert_eq!(ho_ev.event.payload["strategy"], "delta_since_target_last_seen");
                    deltas += 1;
                }
            }
        }
        svc.submit(&commit, &sb.0)?;
        svc.drain().await?;
        if round == 1 {
            let pt_owned = pre_codex_pt.clone();
            kernel.submit_write(move |tx| {
                tx.execute("INSERT INTO orchestration_v2_projection_turn_items (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json) VALUES ('ti-cmd-1','t-switch','run:m-1','node:m-1',?1,50,'command_execution','completed','2025-06-01T00:00:05Z',?2)",
                    (&pt_owned, json!({"id":"ti-cmd-1","type":"command_execution","command":"cargo test","output":"24 passed","exitCode":0}).to_string()))?;
                tx.execute("INSERT INTO orchestration_v2_projection_turn_items (turn_item_id,thread_id,run_id,node_id,provider_thread_id,ordinal,type,status,updated_at,payload_json) VALUES ('ti-fc-1','t-switch','run:m-1','node:m-1',?1,51,'file_change','completed','2025-06-01T00:00:05Z',?2)",
                    (&pt_owned, json!({"id":"ti-fc-1","type":"file_change","changes":[{"path":"src/engine.rs"}]}).to_string()))?;
                Ok(())
            })?;
        }
        let rows = OutboxStore::new(Arc::clone(&kernel)).list_rows()?;
        let turn_id = format!("eff:m-{round}:0");
        let turn = rows.iter().find(|r| r.effect_id == turn_id).ok_or("missing turn effect")?;
        assert_eq!(turn.effect_type, OutboxEffectType::ProviderTurnStart);
        assert_eq!(turn.status, OutboxStatus::Succeeded, "round {round}");
        assert!(!rows.iter().any(|r| r.status != OutboxStatus::Succeeded), "round {round}: {rows:?}");
    }
    let raw_log = std::fs::read_to_string(&log)?;
    let post_lines: Vec<&str> = raw_log.lines().skip(18).collect();
    assert!(!post_lines.is_empty() && post_lines.iter().all(|l| !l.contains("PRE_CLEAR_LEAK_GUARD_9911")));
    assert!(raw_log.contains("codex|turn|resumed=true|"));
    println!("[stress-01] 24 rounds OK: handoffs={handoffs}, delta_reuses={deltas}");
    svc.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn stress_02_concurrent_steer_context_boundary_fallback_and_cascade_stop() -> TestResult {
    let sb = Sandbox::new("s02-steer-stop")?;
    let (log, patch) = (sb.0.join("fake.log"), sb.0.join("patch.rs"));
    std::fs::write(&patch, "pub fn ok() {}\n")?;
    let size = std::fs::metadata(&patch)?.len();
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let svc = start_service(&sink, &log, &[])?.with_steering_attachments(move |files| {
        let [file] = files else { return Err("unexpected attachment count") };
        if file["id"] != "att-1" || file["sizeBytes"] != size || !patch.is_file() {
            return Err("missing stored attachment");
        }
        Ok(vec![patch.clone()])
    });
    let mut sec = 10u32;

    // 2A: Mid-stream concurrent Steer carrying @terminal + @file <coop_context version="1"> + attachment.
    create_thread(&sink, "s-cr", "t-steer", "codex", "auto", &mut sec)?;
    let mut rx = sink.subscribe_thread("t-steer");
    let c1 = dispatch_msg(&sink, ("s-r1", "t-steer", "sm1"), "[HOLD_UNTIL_STEERS:2] base", ("codex", "gpt-5.4"), &mut sec)?;
    svc.submit(&c1, &sb.0)?;
    wait_streaming(&mut rx, "t-steer").await?;
    sec += 1;
    let s1 = sink.decide_and_commit(env_cmd("s-st1", "t-steer", "message.dispatch", json!({
        "messageId":"stm1","text":"Fix [cargo](coop-context://v1/terminal/t1) and [patch.rs](coop-context://v1/file/f1)",
        "attachments":[{"id":"att-1","type":"file","name":"patch.rs","sizeBytes":size}],
        "context":{"version":1,"records":[
            {"contextId":"t1","kind":"terminal","terminalLabel":"cargo","lineStart":1,"lineEnd":2,"text":"E0308 type mismatch"},
            {"contextId":"f1","kind":"file","attachmentId":"att-1","name":"patch.rs","mimeType":"text/plain","sizeBytes":15}
        ]},
        "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"steer_active","targetRunId":"run:s-r1"}
    }), sec))?;
    sec += 1;
    let s2 = sink.decide_and_commit(env_cmd("s-st2", "t-steer", "message.dispatch", json!({
        "messageId":"stm2","text":"second concurrent steer","attachments":[],"modelSelection":{"instanceId":"codex","model":"gpt-5.4"},
        "dispatchMode":{"type":"steer_active","targetRunId":"run:s-r1"}
    }), sec))?;
    assert!(s1.committed && s2.committed);
    for (p, q) in [("s-p1", "run:s-st1"), ("s-p2", "run:s-st2")] {
        sec += 1;
        sink.decide_and_commit(env_cmd(p, "t-steer", "queued-message.promote-to-steer", json!({"queuedRunId":q,"targetRunId":"run:s-r1","whenReady":true}), sec))?;
    }
    svc.wake_steering("t-steer", "run:s-r1");
    tokio::time::timeout(std::time::Duration::from_secs(30), svc.drain()).await??;
    let steer_ok = OutboxStore::new(Arc::clone(&kernel)).list_rows()?.into_iter()
        .filter(|r| r.effect_type == OutboxEffectType::ProviderTurnSteer && r.status == OutboxStatus::Succeeded).count();
    assert_eq!(steer_ok, 2);
    let log_txt = std::fs::read_to_string(&log)?;
    assert!(log_txt.contains("codex|steer|1|") && log_txt.contains("coop_context") && log_txt.contains("E0308 type mismatch") && log_txt.contains("patch.rs"));
    assert!(log_txt.contains("codex|steer|2|") && log_txt.contains("second concurrent steer"));

    // 2B: Turn-ending boundary Steer fallback (unacked turn-end & refused steer -> steerFollowUpOfRunId).
    create_thread(&sink, "b-cr", "t-bound", "codex", "auto", &mut sec)?;
    for (tag, dir_tag) in [("end", "[END_BEFORE_STEER_ACK]"), ("refuse", "[REFUSE_STEER]")] {
        let mut rx_b = sink.subscribe_thread("t-bound");
        let (cid, rid) = (format!("b-r-{tag}"), format!("run:b-r-{tag}"));
        let cb = dispatch_msg(&sink, (&cid, "t-bound", &format!("bm-{tag}")), &format!("{dir_tag} work"), ("codex", "gpt-5.4"), &mut sec)?;
        svc.submit(&cb, &sb.0)?;
        wait_streaming(&mut rx_b, "t-bound").await?;
        sec += 1;
        sink.decide_and_commit(env_cmd(&format!("b-st-{tag}"), "t-bound", "message.dispatch", json!({
            "messageId":format!("bstm-{tag}"),"text":format!("must-not-drop-{tag}"),"attachments":[],
            "modelSelection":{"instanceId":"codex","model":"gpt-5.4"},"dispatchMode":{"type":"steer_active","targetRunId":rid}
        }), sec))?;
        sec += 1;
        sink.decide_and_commit(env_cmd(&format!("b-pr-{tag}"), "t-bound", "queued-message.promote-to-steer",
            json!({"queuedRunId":format!("run:b-st-{tag}"),"targetRunId":rid,"whenReady":true}), sec))?;
        svc.wake_steering("t-bound", &rid);
        svc.drain().await?;
        let fb: (String, String, String) = kernel.read(|db| Ok(db.query_row(
            "SELECT r.run_id,r.status,m.search_text FROM orchestration_v2_projection_runs r JOIN orchestration_v2_projection_messages m ON m.thread_id=r.thread_id AND m.run_id=r.run_id AND m.role='user' WHERE r.thread_id='t-bound' AND json_extract(r.payload_json,'$.steerFollowUpOfRunId')=?1",
            [&rid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?))?;
        assert_eq!(fb.1, "queued");
        assert!(fb.2.contains(&format!("must-not-drop-{tag}")));
        sec += 1;
        let resumed = sink.decide_and_commit(env_cmd(&format!("b-res-{tag}"), "t-bound", "queue.resume", json!({"afterCompletedRunId":rid}), sec))?;
        svc.submit(&resumed, &sb.0)?; svc.drain().await?;
        assert_eq!(run_status(&kernel, "t-bound", &fb.0)?, "completed");
    }

    // 2C: Concurrent thread.stop + Force Stop across main thread + 3 live app_owned subagents.
    create_thread(&sink, "m-cr", "t-main", "codex", "full-access", &mut sec)?;
    let mut all_rx = sink.subscribe_all();
    let mc = dispatch_msg(&sink, ("m-r1", "t-main", "mm1"), "[HOLD_UNTIL_STOP] parent", ("codex", "gpt-5.4"), &mut sec)?;
    svc.submit(&mc, &sb.0)?;
    wait_streaming(&mut all_rx, "t-main").await?;
    let mut children = Vec::new();
    for i in 0..3 {
        sec += 1;
        let sc = sink.decide_and_commit(env_cmd(&format!("sub-{i}"), "t-main", "delegated_task.request", json!({
            "parentRunId":"run:m-r1","parentNodeId":"node:m-r1","task":format!("[HOLD_UNTIL_STOP] child {i}"),
            "runtimeMode":"full-access","interactionMode":"default","createdBy":"agent","creationSource":"mcp",
            "modelSelection":{"instanceId":"codex","model":"gpt-5.4"}
        }), sec))?;
        children.push(sc.events.iter().find(|e| e.event.event_type == "thread.created").ok_or("missing child")?.event.base.thread_id.clone());
        svc.submit(&sc, &sb.0)?;
    }
    let mut ready = HashMap::<String, bool>::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while ready.len() < children.len() {
        let ev = tokio::time::timeout_at(deadline, all_rx.recv()).await??;
        if ev.event.event_type == "message.updated"
            && ev.event.payload["streaming"] == true && children.contains(&ev.event.base.thread_id)
        {
            ready.insert(ev.event.base.thread_id.clone(), true);
        }
    }
    let (sk1, sk2, t1, t2) = (sink.clone(), sink.clone(), sec + 1, sec + 2);
    sec += 2;
    let (r1, r2) = tokio::join!(
        tokio::task::spawn_blocking(move || sk1.decide_and_commit(env_cmd("stop-a", "t-main", "thread.stop", json!({}), t1))),
        tokio::task::spawn_blocking(move || sk2.decide_and_commit(env_cmd("stop-b", "t-main", "thread.stop", json!({}), t2))),
    );
    let _ = svc.interrupt("t-main", "run:m-r1");
    assert!(r1?.is_ok() && r2?.is_ok());
    svc.drain().await?;
    let (zombies, sub_int): (i64, i64) = kernel.read(|db| Ok((
        db.query_row("SELECT count(*) FROM orchestration_v2_projection_runs WHERE status IN ('pending','preparing','starting','running','waiting')", [], |r| r.get(0))?,
        db.query_row("SELECT count(*) FROM orchestration_v2_projection_subagents WHERE thread_id='t-main' AND origin='app_owned' AND status='interrupted'", [], |r| r.get(0))?,
    )))?;
    assert_eq!((zombies, sub_int), (0, 3));
    run_turn((&sink, &svc, &sb.0), ("m-after", "t-main", "mm2"), "normal after stop", ("codex", "gpt-5.4"), &mut sec).await?;
    assert_eq!(run_status(&kernel, "t-main", "run:m-after")?, "completed");
    println!("[stress-02] Steer(2) + boundary fallback(2) + cascade Stop(main+3 children) OK");
    svc.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn stress_03_chaos_fault_injection_zero_bricking() -> TestResult {
    let sb = Sandbox::new("s03-chaos")?;
    let (log, crash_flag, corrupt_flag) = (sb.0.join("fake.log"), sb.0.join("crash.flag"), sb.0.join("corrupt.flag"));
    let kernel = Arc::new(SqliteKernel::open(&sb.0.join("state.sqlite"))?);
    let sink = EventSink::new(Arc::clone(&kernel));
    let svc = start_service(&sink, &log, &[
        ("COOP_FAKE_CRASH_ONCE", &crash_flag.to_string_lossy()),
        ("COOP_FAKE_CORRUPT_ONCE", &corrupt_flag.to_string_lossy()),
    ])?;
    let mut sec = 100u32;

    let check_fault_then_ok = |tid: &str, fail_run: &str, ok_run: &str| -> TestResult {
        let (fst, err_cnt, stuck, ost): (String, i64, i64, String) = kernel.read(|db| Ok((
            db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2", (tid, fail_run), |r| r.get(0))?,
            db.query_row("SELECT count(*) FROM orchestration_v2_projection_turn_items WHERE thread_id=?1 AND run_id=?2 AND type='error' AND status='failed'", (tid, fail_run), |r| r.get(0))?,
            db.query_row("SELECT count(*) FROM orchestration_v2_projection_messages WHERE thread_id=?1 AND streaming=1", [tid], |r| r.get(0))?,
            db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2", (tid, ok_run), |r| r.get(0))?,
        )))?;
        assert_eq!((fst.as_str(), stuck, ost.as_str()), ("failed", 0, "completed"), "{tid} fault recovery failed");
        assert!(err_cnt >= 1, "{tid}/{fail_run} missing visible error turn-item");
        Ok(())
    };

    let rt = (&sink, &svc, sb.0.as_path());
    // (a) Startup crash exit 137 (Codex entry crash + Claude post-session crash) -> error item + next turn OK.
    for (tid, inst, model, warmup) in [("t-crash-cx", "codex", "gpt-5.4", false), ("t-crash-cl", "claudeAgent", "claude-sonnet-4-6", true)] {
        create_thread(&sink, &format!("cr-{tid}"), tid, inst, "auto", &mut sec)?;
        if warmup { run_turn(rt, (&format!("w-{tid}"), tid, &format!("mw-{tid}")), "warmup", (inst, model), &mut sec).await?; }
        std::fs::write(&crash_flag, "137")?;
        run_turn(rt, (&format!("f-{tid}"), tid, &format!("mf-{tid}")), "[CRASH_137] boom", (inst, model), &mut sec).await?;
        run_turn(rt, (&format!("ok-{tid}"), tid, &format!("mok-{tid}")), "recover normal", (inst, model), &mut sec).await?;
        check_fault_then_ok(tid, &format!("run:f-{tid}"), &format!("run:ok-{tid}"))?;
    }
    // (b) Malformed/truncated JSON frame (handshake & mid-stream) -> error item + next turn OK.
    for (tid, inst, model, tag) in [("t-mal-hs", "codex", "gpt-5.4", "[MALFORMED_HANDSHAKE]"), ("t-mal-st", "codex", "gpt-5.4", "[MALFORMED_STREAM]"), ("t-mal-cl", "claudeAgent", "claude-sonnet-4-6", "[MALFORMED_STREAM]")] {
        create_thread(&sink, &format!("cr-{tid}"), tid, inst, "auto", &mut sec)?;
        run_turn(rt, (&format!("f-{tid}"), tid, &format!("mf-{tid}")), &format!("{tag} bad"), (inst, model), &mut sec).await?;
        run_turn(rt, (&format!("ok-{tid}"), tid, &format!("mok-{tid}")), "normal after bad", (inst, model), &mut sec).await?;
        check_fault_then_ok(tid, &format!("run:f-{tid}"), &format!("run:ok-{tid}"))?;
    }
    // (c) Corrupt nativeThreadRef -> single-turn transparent fallback to fresh session + full_thread_summary + updated strong ref!
    for (tid, inst, model) in [("t-rec-cx", "codex", "gpt-5.4"), ("t-rec-cl", "claudeAgent", "claude-sonnet-4-6")] {
        create_thread(&sink, &format!("cr-{tid}"), tid, inst, "auto", &mut sec)?;
        std::fs::write(&corrupt_flag, "1")?;
        run_turn(rt, (&format!("r1-{tid}"), tid, &format!("m1-{tid}")), "seed history alpha", (inst, model), &mut sec).await?;
        let old_ref: String = kernel.read(|db| Ok(db.query_row("SELECT json_extract(payload_json,'$.nativeThreadRef.nativeId') FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1", [tid], |r| r.get(0))?))?;
        assert!(old_ref.starts_with("corrupt-"));
        run_turn(rt, (&format!("r2-{tid}"), tid, &format!("m2-{tid}")), "continue seamlessly", (inst, model), &mut sec).await?;
        let (st2, strat, new_ref, strength): (String, String, String, String) = kernel.read(|db| Ok((
            db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE thread_id=?1 AND run_id=?2", (tid, format!("run:r2-{tid}")), |r| r.get(0))?,
            db.query_row("SELECT strategy FROM orchestration_v2_projection_context_handoffs WHERE thread_id=?1 AND target_run_id=?2", (tid, format!("run:r2-{tid}")), |r| r.get(0))?,
            db.query_row("SELECT json_extract(payload_json,'$.nativeThreadRef.nativeId') FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1", [tid], |r| r.get(0))?,
            db.query_row("SELECT json_extract(payload_json,'$.nativeThreadRef.strength') FROM orchestration_v2_projection_provider_threads WHERE thread_id=?1", [tid], |r| r.get(0))?,
        )))?;
        assert_eq!((st2.as_str(), strat.as_str(), strength.as_str()), ("completed", "full_thread_summary", "strong"));
        assert_ne!(new_ref, old_ref);
        run_turn(rt, (&format!("r3-{tid}"), tid, &format!("m3-{tid}")), "third turn on fresh ref", (inst, model), &mut sec).await?;
        assert_eq!(run_status(&kernel, tid, &format!("run:r3-{tid}"))?, "completed");
    }
    // (d) Expired Running Outbox lease: late old worker succeed_fenced rejected; new worker takes over cleanly.
    let lease_kernel = Arc::new(SqliteKernel::open(&sb.0.join("lease.sqlite"))?);
    let lease_store = OutboxStore::with_lease_ttl(Arc::clone(&lease_kernel), 500);
    lease_store.enqueue("c-l1", &OutboxDecision { effect_id: "eff-exp-1".into(), thread_id: "t-exp".into(), effect_type: OutboxEffectType::CheckpointCapture, payload: json!({}) }, 1_000)?;
    assert_eq!(lease_store.claim_next("stale-worker-1", ClaimPlanOptions { now_ms: 1_000, concurrency: 4, ..Default::default() })?.ok_or("no old claim")?.attempt_count, 1);
    assert_eq!(lease_store.claim_next("fresh-worker-2", ClaimPlanOptions { now_ms: 2_000, concurrency: 4, ..Default::default() })?.ok_or("no takeover")?.attempt_count, 2);
    assert!(matches!(lease_store.succeed_fenced("eff-exp-1", "stale-worker-1", 1, 2_050), Err(RuntimeError::OutboxFenceViolation { .. })));
    assert!(matches!(lease_store.heartbeat_fenced("eff-exp-1", "stale-worker-1", Some(1), 2_050), Err(RuntimeError::OutboxFenceViolation { .. })));
    lease_store.succeed_fenced("eff-exp-1", "fresh-worker-2", 2, 2_100)?;
    create_thread(&sink, "cr-lease", "t-live-lease", "codex", "auto", &mut sec)?;
    kernel.submit_write(|tx| {
        tx.execute("INSERT INTO orchestration_v2_effect_outbox (effect_id,command_id,thread_id,effect_type,payload_json,status,attempt_count,available_at,lease_owner,lease_expires_at,created_at,updated_at) VALUES ('eff-replay','cz1','t-live-lease','provider-session.detach','{}','running',1,'1000','zombie-w1','1500','1000','1000')", [])?;
        tx.execute("INSERT INTO orchestration_v2_effect_outbox (effect_id,command_id,thread_id,effect_type,payload_json,status,attempt_count,available_at,lease_owner,lease_expires_at,created_at,updated_at) VALUES ('eff-proc','cz2','t-live-lease','provider-session.apply-runtime-policy','{}','running',1,'1000','zombie-w2','1500','1000','1000')", [])?;
        Ok(())
    })?;
    assert!(matches!(OutboxStore::new(Arc::clone(&kernel)).succeed_fenced("eff-replay", "zombie-w1", 1, 1_900_000_000_000), Err(RuntimeError::OutboxFenceViolation { .. })));
    assert!(matches!(OutboxStore::new(Arc::clone(&kernel)).succeed_fenced("eff-proc", "zombie-w2", 1, 1_900_000_000_000), Err(RuntimeError::OutboxFenceViolation { .. })));
    run_turn(rt, ("l-turn", "t-live-lease", "ml1"), "unblocked after expired leases", ("codex", "gpt-5.4"), &mut sec).await?;
    let (rep_st, proc_st, turn_st): (String, String, String) = kernel.read(|db| Ok((
        db.query_row("SELECT status FROM orchestration_v2_effect_outbox WHERE effect_id='eff-replay'", [], |r| r.get(0))?,
        db.query_row("SELECT status FROM orchestration_v2_effect_outbox WHERE effect_id='eff-proc'", [], |r| r.get(0))?,
        db.query_row("SELECT status FROM orchestration_v2_projection_runs WHERE run_id='run:l-turn'", [], |r| r.get(0))?,
    )))?;
    assert_eq!((rep_st.as_str(), proc_st.as_str(), turn_st.as_str()), ("succeeded", "cancelled", "completed"));
    println!("[stress-03] Chaos (a) crash-137 + (b) malformed JSON + (c) corrupt resume recovery + (d) expired lease fence OK");
    svc.shutdown().await;
    Ok(())
}
