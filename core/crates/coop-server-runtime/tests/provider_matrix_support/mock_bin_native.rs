//! Cursor, Pi, Muse, and ACP family (`antigravity`, `kiro`, `grok`, `fx`, `acpRegistry`) mocks.
pub const MOCK_CURSOR_PI_SRC: &str = r##"
fn run_cursor() {
    let args: Vec<String> = std::env::args().collect();
    let resume_id = args.windows(2).find(|w| w[0] == "--resume").map(|w| w[1].clone());
    if let Some(ref rid) = resume_id && rid.starts_with("corrupt-") {
        log_line(&format!("cursor|resume_rejected|{rid}"));
        let _ = writeln!(io::stderr(), "cursor corrupt session {rid}");
        std::process::exit(1);
    }
    let mut prompt = String::new();
    let _ = io::stdin().read_to_string(&mut prompt);
    let mut out = io::stdout();
    let (resumed, sid) = (resume_id.is_some(), resume_id.unwrap_or_else(|| next_id("cursor")));
    log_line(&format!("cursor|turn|resumed={resumed}|sid={sid}|raw={prompt}"));
    emit(&mut out, &format!(r#"{{"type":"system","subtype":"init","session_id":"{sid}"}}"#));
    if resumed && sid.starts_with("postrun-") {
        emit(&mut out, &format!(r#"{{"type":"result","subtype":"error","is_error":true,"result":"postrun stale cursor session","session_id":"{sid}"}}"#));
        return;
    }
    if prompt.contains("[ERROR_SECRET]") {
        let msg = secret_err("cursor", prompt.contains("[HUGE]"));
        let _ = writeln!(io::stderr(), "cursor stderr Bearer sk-secret123456 {msg}");
        emit(&mut out, &format!(r#"{{"type":"result","subtype":"error","is_error":true,"result":"{msg}","session_id":"{sid}"}}"#));
        return;
    }
    if prompt.contains("[HOLD_STREAM]") {
        emit(&mut out, &format!(r#"{{"type":"assistant","session_id":"{sid}","message":{{"content":[{{"type":"text","text":"streaming-live"}}]}}}}"#));
        park_forever();
    }
    if prompt.contains("[PURE_TOOL]") {
        emit(&mut out, &format!(r#"{{"type":"result","subtype":"success","is_error":false,"session_id":"{sid}"}}"#));
        return;
    }
    emit(&mut out, &format!(
        r#"{{"type":"assistant","session_id":"{sid}","message":{{"content":[{{"type":"text","text":"cursor-b1:"}},{{"type":"text","text":"cursor-b2:{sid}"}}]}}}}"#
    ));
    emit(&mut out, &format!(r#"{{"type":"result","subtype":"success","is_error":false,"result":"","session_id":"{sid}"}}"#));
}

fn run_pi() {
    let args: Vec<String> = std::env::args().collect();
    let resume_path = args.windows(2).find(|w| w[0] == "--session").map(|w| w[1].clone());
    if let Some(ref rp) = resume_path && rp.contains("corrupt-") {
        log_line(&format!("pi|resume_rejected|{rp}"));
        let _ = writeln!(io::stderr(), "pi corrupt session {rp}");
        std::process::exit(1);
    }
    let sb_dir = std::env::var("COOP_FAKE_SANDBOX_DIR")
        .unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().into_owned())
        .replace('\\', "/");
    let resumed = resume_path.is_some();
    let sf = resume_path
        .map(|p| p.replace('\\', "/"))
        .unwrap_or_else(|| format!("{sb_dir}/{}.jsonl", next_id("pi")));
    let stdin = io::stdin();
    let mut out = io::stdout();
    for line in stdin.lock().lines().flatten() {
        let req_id = json_str_field(&line, "id").unwrap_or_else(|| "coop-0".into());
        if line.contains("\"type\":\"get_state\"") {
            emit(&mut out, &format!(
                r#"{{"type":"response","id":"{req_id}","command":"get_state","success":true,"data":{{"sessionFile":"{sf}","isStreaming":false}}}}"#
            ));
        } else if line.contains("\"type\":\"prompt\"") {
            log_line(&format!("pi|turn|resumed={resumed}|sf={sf}|raw={line}"));
            if resumed && sf.contains("postrun-") {
                emit(&mut out, &format!(
                    r#"{{"type":"response","id":"{req_id}","command":"prompt","success":false,"error":"postrun stale pi session"}}"#
                ));
                return;
            }
            if line.contains("[ERROR_SECRET]") {
                let msg = secret_err("pi", line.contains("[HUGE]"));
                let _ = writeln!(io::stderr(), "pi stderr Bearer sk-secret123456 {msg}");
                emit(&mut out, &format!(
                    r#"{{"type":"response","id":"{req_id}","command":"prompt","success":false,"error":"{msg}"}}"#
                ));
                return;
            }
            emit(&mut out, &format!(
                r#"{{"type":"response","id":"{req_id}","command":"prompt","success":true,"data":{{}}}}"#
            ));
            if line.contains("[HOLD_STREAM]") {
                emit(&mut out, r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"streaming-live"}}"#);
                park_forever();
            }
            if line.contains("[PURE_TOOL]") {
                emit(&mut out, r#"{"type":"agent_settled","aborted":false,"error":null}"#);
                return;
            }
            emit(&mut out, &format!(
                r#"{{"type":"message_update","assistantMessageEvent":{{"type":"text_delta","delta":"pi-ok:{sf}"}}}}"#
            ));
            emit(&mut out, r#"{"type":"message_end","message":{"role":"assistant","stopReason":"stop","usage":{"totalTokens":42}}}"#);
            emit(&mut out, r#"{"type":"agent_settled","aborted":false,"error":null}"#);
            return;
        }
    }
}
"##;

pub const MOCK_MUSE_ACP_SRC: &str = r##"
fn json_id_token(line: &str) -> String {
    if let Some(rest) = line.split("\"id\":").nth(1) {
        let trimmed = rest.trim_start();
        if let Some(after) = trimmed.strip_prefix('"') {
            let s: String = after.chars().take_while(|c| *c != '"').collect();
            return format!("\"{s}\"");
        }
        let num: String = trimmed.chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
        if !num.is_empty() {
            return num;
        }
    }
    "1".into()
}

fn run_muse() {
    let stdin = io::stdin();
    let mut out = io::stdout();
    let (mut sid, mut resumed) = (String::new(), false);
    for line in stdin.lock().lines().flatten() {
        let method = json_str_field(&line, "method").unwrap_or_default();
        if method == "initialized" || method.is_empty() {
            continue;
        }
        let id = json_id_token(&line);
        match method.as_str() {
            "initialize" => {
                emit(&mut out, &format!(r#"{{"id":{id},"result":{{"schema":{{"version":1,"fingerprint":"mock"}},"grantedCapabilities":[]}}}}"#));
            }
            "session/start" | "session/resume" => {
                resumed = method == "session/resume";
                sid = json_str_field(&line, "sessionId").unwrap_or_else(|| next_id("muse"));
                if resumed && consume_flag("COOP_FAKE_CORRUPT_ONCE") {
                    emit(&mut out, &format!(r#"{{"id":{id},"error":{{"code":-32001,"message":"stale muse session"}}}}"#));
                    return;
                }
                emit(&mut out, &format!(r#"{{"id":{id},"result":{{"session":{{"sessionId":"{sid}"}}}}}}"#));
            }
            "turn/start" => {
                let turn_id = json_str_field(&line, "commandId").unwrap_or_else(|| "t1".into());
                log_line(&format!("muse|turn|resumed={resumed}|sid={sid}|raw={line}"));
                emit(&mut out, &format!(r#"{{"id":{id},"result":{{"turnId":"{turn_id}"}}}}"#));
                emit(&mut out, &format!(r#"{{"method":"turn/started","params":{{"sessionId":"{sid}","turnId":"{turn_id}"}}}}"#));
                if resumed && consume_flag("COOP_FAKE_POSTRUN_ONCE") {
                    emit(&mut out, &format!(r#"{{"method":"turn/completed","params":{{"sessionId":"{sid}","turnId":"{turn_id}","terminal":"failed","error":{{"message":"postrun stale muse session"}}}}}}"#));
                    return;
                }
                if line.contains("[ERROR_SECRET]") {
                    let msg = secret_err("muse", line.contains("[HUGE]"));
                    let _ = writeln!(io::stderr(), "muse stderr Bearer sk-secret123456 {msg}");
                    emit(&mut out, &format!(r#"{{"method":"turn/completed","params":{{"sessionId":"{sid}","turnId":"{turn_id}","terminal":"failed","error":{{"message":"{msg}"}}}}}}"#));
                    return;
                }
                if line.contains("[HOLD_STREAM]") {
                    emit(&mut out, &format!(r#"{{"method":"item/updated","params":{{"sessionId":"{sid}","item":{{"itemId":"m1","turnId":"{turn_id}","kind":"agentMessage","revision":1,"status":"inProgress","text":"streaming-live"}}}}}}"#));
                    park_forever();
                }
                emit(&mut out, &format!(r#"{{"method":"item/updated","params":{{"sessionId":"{sid}","item":{{"itemId":"tc1","turnId":"{turn_id}","kind":"toolCall","revision":1,"status":"completed","toolName":"bash","input":{{"cmd":"ok"}},"output":"ok"}}}}}}"#));
                emit(&mut out, &format!(r#"{{"method":"item/updated","params":{{"sessionId":"{sid}","item":{{"itemId":"m1","turnId":"{turn_id}","kind":"agentMessage","revision":1,"status":"inProgress","text":"muse-ok:"}}}}}}"#));
                emit(&mut out, &format!(r#"{{"method":"item/updated","params":{{"sessionId":"{sid}","item":{{"itemId":"m1","turnId":"{turn_id}","kind":"agentMessage","revision":2,"status":"completed","text":"muse-ok:{sid}"}}}}}}"#));
                emit(&mut out, &format!(r#"{{"method":"turn/completed","params":{{"sessionId":"{sid}","turnId":"{turn_id}","terminal":"completed"}}}}"#));
                return;
            }
            _ => emit(&mut out, &format!(r#"{{"id":{id},"result":{{}}}}"#)),
        }
    }
}

fn run_acp(driver: &str) {
    let stdin = io::stdin();
    let mut out = io::stdout();
    let (mut sid, mut resumed) = (String::new(), false);
    for line in stdin.lock().lines().flatten() {
        let method = json_str_field(&line, "method").unwrap_or_default();
        if method.is_empty() { continue; }
        let id = json_id_token(&line);
        match method.as_str() {
            "initialize" => {
                emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":1,"agentInfo":{{"name":"mock-{driver}","version":"1.0.0"}},"agentCapabilities":{{"loadSession":true}},"authMethods":[]}}}}"#));
            }
            "session/new" => {
                sid = next_id(driver);
                emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"sessionId":"{sid}"}}}}"#));
            }
            "session/load" | "session/resume" => {
                resumed = true;
                sid = json_str_field(&line, "sessionId").unwrap_or_default();
                if sid.starts_with("corrupt-") {
                    log_line(&format!("acp|{driver}|resume_rejected|{sid}"));
                    emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32001,"message":"stale acp session"}}}}"#));
                    return;
                }
                emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"sessionId":"{sid}"}}}}"#));
            }
            "session/set_model" | "session/set_config_option" | "session/set_mode" => {
                emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#));
            }
            "session/prompt" => {
                log_line(&format!("acp|{driver}|turn|resumed={resumed}|sid={sid}|raw={line}"));
                if resumed && sid.starts_with("postrun-") {
                    emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32001,"message":"postrun stale acp session"}}}}"#));
                    return;
                }
                if line.contains("[ERROR_SECRET]") {
                    let msg = secret_err(driver, line.contains("[HUGE]"));
                    let _ = writeln!(io::stderr(), "acp {driver} stderr Bearer sk-secret123456 {msg}");
                    emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32000,"message":"{msg}"}}}}"#));
                    return;
                }
                if line.contains("[HOLD_STREAM]") {
                    emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"{sid}","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"streaming-live"}}}}}}}}"#));
                    park_forever();
                }
                let stop_reason = if line.contains("[STOP_REASON:max_tokens]") {
                    "max_tokens"
                } else if line.contains("[STOP_REASON:max_turn_requests]") {
                    "max_turn_requests"
                } else if line.contains("[STOP_REASON:stop_sequence]") {
                    "stop_sequence"
                } else {
                    "end_turn"
                };
                emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"{sid}","update":{{"sessionUpdate":"tool_call","title":"read_file","status":"in_progress","rawInput":{{"p":"a"}}}}}}}}"#));
                emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"{sid}","update":{{"sessionUpdate":"tool_call_update","title":"read_file","status":"completed","rawOutput":"ok"}}}}}}"#));
                emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"{sid}","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"{driver}-ok:{sid}"}}}}}}}}"#));
                emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"stopReason":"{stop_reason}"}}}}"#));
                return;
            }
            _ => emit(&mut out, &format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#)),
        }
    }
}
"##;
