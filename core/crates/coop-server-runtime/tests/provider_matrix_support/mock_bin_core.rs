//! Shared mock binary runtime, Codex driver mock, Claude driver mock, and `main` dispatcher.
pub const MOCK_CORE_SRC: &str = r##"
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, mpsc};

fn log_line(entry: &str) {
    if let Ok(p) = std::env::var("COOP_FAKE_LOG")
        && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p)
    {
        let _ = writeln!(f, "{entry}");
    }
}

fn emit(out: &mut io::Stdout, s: &str) {
    let _ = writeln!(out, "{s}");
    let _ = out.flush();
}

fn signal_ready() -> Option<TcpStream> {
    let addr = std::env::var("COOP_FAKE_READY_ADDR").ok()?;
    let mut s = TcpStream::connect(addr).ok()?;
    let _ = writeln!(s, "{}", std::process::id());
    let _ = s.flush();
    Some(s)
}

fn park_forever() -> ! {
    let _keepalive = signal_ready();
    loop {
        std::thread::park();
    }
}

fn consume_flag(env_key: &str) -> bool {
    if let Ok(p) = std::env::var(env_key) {
        fs::remove_file(&p).is_ok()
    } else {
        false
    }
}

fn next_id(prefix: &str) -> String {
    if consume_flag("COOP_FAKE_CORRUPT_ONCE") {
        return format!("corrupt-{prefix}-1");
    }
    if consume_flag("COOP_FAKE_POSTRUN_ONCE") {
        return format!("postrun-{prefix}-1");
    }
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64);
    format!("{prefix}-s-{}-{n}", std::process::id())
}

fn json_str_field(line: &str, key: &str) -> Option<String> {
    let rest = line.split(&format!("\"{key}\":\"")).nth(1)?;
    let (mut out, mut esc) = (String::new(), false);
    for ch in rest.chars() {
        if esc {
            out.push(ch);
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn read_http(s: &mut TcpStream) -> Option<(String, String, String)> {
    let (mut buf, mut tmp) = (Vec::new(), [0u8; 4096]);
    let end = loop {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut ls = head.lines();
    let mut parts = ls.next()?.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.split('?').next()?.to_owned();
    let clen = ls
        .find_map(|l| {
            l.split_once(':')
                .filter(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    while buf.len() < end + clen {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[end..(end + clen).min(buf.len())]).into_owned();
    Some((method, path, body))
}
"##;

pub const MOCK_CODEX_CLAUDE_MAIN_SRC: &str = r##"
fn write_json(s: &mut TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.write_all(resp.as_bytes());
    let _ = s.flush();
}

fn secret_err(driver: &str, huge: bool) -> String {
    let base = format!("UPSTREAM_ERR_{driver} failed auth Authorization: Bearer sk-secret123456");
    if huge {
        format!("{base} {}", "x".repeat(5000))
    } else {
        base
    }
}

fn run_codex() {
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    let mut out = io::stdout();
    let Some(Ok(_)) = lines.next() else { return };
    emit(&mut out, r#"{"id":1,"result":{}}"#);
    let (Some(Ok(_)), Some(Ok(open))) = (lines.next(), lines.next()) else { return };
    let resumed = open.contains("\"thread/resume\"");
    let tid = if resumed {
        let id = json_str_field(&open, "threadId").unwrap_or_default();
        if id.starts_with("corrupt-") {
            log_line(&format!("codex|resume_rejected|{id}"));
            emit(&mut out, r#"{"id":2,"error":{"code":-32000,"message":"stale codex thread"}}"#);
            return;
        }
        id
    } else {
        next_id("codex")
    };
    emit(&mut out, &format!(r#"{{"id":2,"result":{{"thread":{{"id":"{tid}"}}}}}}"#));
    let Some(Ok(turn)) = lines.next() else { return };
    log_line(&format!("codex|turn|resumed={resumed}|tid={tid}|raw={turn}"));
    if resumed && tid.starts_with("postrun-") {
        emit(&mut out, r#"{"id":3,"error":{"code":-32000,"message":"postrun stale codex session"}}"#);
        return;
    }
    if turn.contains("[ERROR_SECRET]") {
        let msg = secret_err("codex", turn.contains("[HUGE]"));
        let _ = writeln!(io::stderr(), "codex stderr Bearer sk-secret123456 {msg}");
        emit(&mut out, &format!(r#"{{"id":3,"error":{{"code":-32001,"message":"{msg}"}}}}"#));
        return;
    }
    emit(&mut out, r#"{"id":3,"result":{"turn":{"id":"turn-1"}}}"#);
    if turn.contains("[HOLD_STREAM]") {
        emit(&mut out, &format!(r#"{{"method":"item/agentMessage/delta","params":{{"threadId":"{tid}","turnId":"turn-1","itemId":"m1","delta":"streaming-live"}}}}"#));
        park_forever();
    }
    emit(&mut out, &format!(r#"{{"method":"item/started","params":{{"threadId":"{tid}","turnId":"turn-1","item":{{"id":"tc1","type":"commandExecution","command":"echo ok","status":"inProgress"}}}}}}"#));
    emit(&mut out, &format!(r#"{{"method":"item/completed","params":{{"threadId":"{tid}","turnId":"turn-1","item":{{"id":"tc1","type":"commandExecution","command":"echo ok","status":"completed","exitCode":0}}}}}}"#));
    emit(&mut out, &format!(r#"{{"method":"item/agentMessage/delta","params":{{"threadId":"{tid}","turnId":"turn-1","itemId":"m1","delta":"codex-ok:{tid}"}}}}"#));
    emit(&mut out, &format!(r#"{{"method":"item/completed","params":{{"threadId":"{tid}","turnId":"turn-1","item":{{"id":"m1","type":"agentMessage","text":"codex-ok:{tid}"}}}}}}"#));
    emit(&mut out, &format!(r#"{{"method":"turn/completed","params":{{"threadId":"{tid}","turn":{{"id":"turn-1","status":"completed"}}}}}}"#));
}

fn run_claude() {
    let args: Vec<String> = std::env::args().collect();
    let resume_id = args.windows(2).find(|w| w[0] == "--resume").map(|w| w[1].clone());
    if let Some(ref rid) = resume_id && rid.starts_with("corrupt-") {
        log_line(&format!("claude|resume_rejected|{rid}"));
        let _ = writeln!(io::stderr(), "claude stale resume {rid}");
        std::process::exit(1);
    }
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    let mut out = io::stdout();
    let Some(Ok(init)) = lines.next() else { return };
    let req_id = json_str_field(&init, "request_id").unwrap_or_else(|| "init".into());
    emit(&mut out, &format!(r#"{{"type":"control_response","response":{{"request_id":"{req_id}","subtype":"success","response":{{}}}}}}"#));
    let Some(Ok(user)) = lines.next() else { return };
    let (resumed, sid) = (resume_id.is_some(), resume_id.unwrap_or_else(|| next_id("claude")));
    log_line(&format!("claude|turn|resumed={resumed}|sid={sid}|raw={user}"));
    emit(&mut out, &format!(r#"{{"type":"system","subtype":"init","session_id":"{sid}"}}"#));
    if resumed && sid.starts_with("postrun-") {
        emit(&mut out, &format!(r#"{{"type":"result","subtype":"error_during_execution","is_error":true,"result":"postrun stale claude session","session_id":"{sid}"}}"#));
        return;
    }
    if user.contains("[ERROR_SECRET]") {
        let msg = secret_err("claudeAgent", user.contains("[HUGE]"));
        let _ = writeln!(io::stderr(), "claude stderr Bearer sk-secret123456 {msg}");
        emit(&mut out, &format!(r#"{{"type":"result","subtype":"error_during_execution","is_error":true,"result":"{msg}","session_id":"{sid}"}}"#));
        return;
    }
    if user.contains("[HOLD_STREAM]") {
        emit(&mut out, r#"{"type":"assistant","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"streaming-live"}]}}"#);
        park_forever();
    }
    emit(&mut out, r#"{"type":"assistant","message":{"id":"m1","role":"assistant","content":[{"type":"tool_use","id":"tu1","name":"read_file","input":{"path":"README.md"}},{"type":"text","text":"claude-ok:"}]}}"#);
    emit(&mut out, &format!(r#"{{"type":"assistant","message":{{"id":"m2","role":"assistant","content":[{{"type":"text","text":"claude-ok:{sid}"}}]}}}}"#));
    emit(&mut out, &format!(r#"{{"type":"result","subtype":"success","session_id":"{sid}"}}"#));
}

fn main() {
    if consume_flag("COOP_FAKE_HOLD_HANDSHAKE") {
        park_forever();
    }
    match std::env::var("COOP_FAKE_DRIVER").as_deref() {
        Ok("codex") => run_codex(),
        Ok("claudeAgent") => run_claude(),
        Ok("opencode_v2") => run_opencode_v2(),
        Ok("opencode_v1") => run_opencode_v1(),
        Ok("cursor") => run_cursor(),
        Ok("pi") => run_pi(),
        Ok("muse") => run_muse(),
        Ok(acp_drv) => run_acp(acp_drv),
        Err(_) => run_codex(),
    }
}
"##;
