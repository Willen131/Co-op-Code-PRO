//! OpenCode v2 (`v2.6.6` without `executionID`) and OpenCode v1 (`v1.5.0`) local HTTP+SSE mocks.
pub const MOCK_OPENCODE_V2_SRC: &str = r##"
fn run_opencode_v2() {
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else { std::process::exit(1); };
    let Ok(addr) = listener.local_addr() else { std::process::exit(1); };
    emit(&mut io::stdout(), &format!("opencode server listening on http://127.0.0.1:{}", addr.port()));
    let (tx, rx) = mpsc::channel::<(String, String)>();
    let (rx, tx) = (Arc::new(Mutex::new(Some(rx))), Arc::new(Mutex::new(tx)));
    for stream in listener.incoming().flatten() {
        let (rx, tx) = (Arc::clone(&rx), Arc::clone(&tx));
        std::thread::spawn(move || {
            let mut s = stream;
            let Some((method, path, body)) = read_http(&mut s) else { return };
            if path == "/api/info" {
                write_json(&mut s, "200 OK", r#"{"version":"2.6.6"}"#);
            } else if method == "POST" && path == "/api/session" {
                let sid = next_id("oc2");
                write_json(&mut s, "200 OK", &format!(r#"{{"data":{{"id":"{sid}"}}}}"#));
            } else if method == "GET" && path == "/api/event" {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n");
                let _ = s.flush();
                let Some(r) = rx.lock().ok().and_then(|mut g| g.take()) else { return };
                let mut _keepalive = None;
                while let Ok((sid, mode)) = r.recv() {
                    if mode == "interrupt" {
                        let ev = format!("data: {{\"type\":\"session.execution.interrupted\",\"data\":{{\"sessionID\":\"{sid}\"}}}}\n\n");
                        let _ = s.write_all(ev.as_bytes());
                        let _ = s.flush();
                        return;
                    }
                    if mode == "hold_stream" {
                        let evs = format!(
                            "data: {{\"type\":\"session.execution.started\",\"data\":{{\"sessionID\":\"{sid}\"}}}}\n\n\
                             data: {{\"type\":\"session.text.delta\",\"data\":{{\"sessionID\":\"{sid}\",\"assistantMessageID\":\"m1\",\"ordinal\":0,\"delta\":\"streaming-live\"}}}}\n\n"
                        );
                        let _ = s.write_all(evs.as_bytes());
                        let _ = s.flush();
                        _keepalive = signal_ready();
                        continue;
                    }
                    if mode == "error_secret" {
                        let msg = secret_err("opencode", false);
                        let _ = writeln!(io::stderr(), "opencode v2 stderr Bearer sk-secret123456 {msg}");
                        let evs = format!(
                            "data: {{\"type\":\"session.execution.started\",\"data\":{{\"sessionID\":\"{sid}\"}}}}\n\n\
                             data: {{\"type\":\"session.execution.failed\",\"data\":{{\"sessionID\":\"{sid}\",\"error\":{{\"message\":\"{msg}\"}}}}}}\n\n"
                        );
                        let _ = s.write_all(evs.as_bytes());
                        let _ = s.flush();
                        return;
                    }
                    // v2.6.6 mode: decoy other-session event + omitted executionID on started/succeeded!
                    let evs = format!(
                        "data: {{\"type\":\"session.execution.succeeded\",\"data\":{{\"sessionID\":\"decoy-other\"}}}}\n\n\
                         data: {{\"type\":\"session.execution.started\",\"data\":{{\"sessionID\":\"{sid}\"}}}}\n\n\
                         data: {{\"type\":\"session.tool.called\",\"data\":{{\"sessionID\":\"{sid}\",\"id\":\"t1\",\"name\":\"grep\",\"input\":{{\"q\":\"ok\"}}}}}}\n\n\
                         data: {{\"type\":\"session.tool.success\",\"data\":{{\"sessionID\":\"{sid}\",\"id\":\"t1\",\"name\":\"grep\",\"output\":\"found\"}}}}\n\n\
                         data: {{\"type\":\"session.text.delta\",\"data\":{{\"sessionID\":\"{sid}\",\"assistantMessageID\":\"m1\",\"ordinal\":0,\"delta\":\"oc2-ok:{sid}\"}}}}\n\n\
                         data: {{\"type\":\"session.text.ended\",\"data\":{{\"sessionID\":\"{sid}\",\"assistantMessageID\":\"m1\",\"ordinal\":0,\"text\":\"oc2-ok:{sid}\"}}}}\n\n\
                         data: {{\"type\":\"session.execution.succeeded\",\"data\":{{\"sessionID\":\"{sid}\"}}}}\n\n"
                    );
                    let _ = s.write_all(evs.as_bytes());
                    let _ = s.flush();
                }
            } else if method == "POST" && path.ends_with("/prompt") {
                let sid = path.trim_start_matches("/api/session/").trim_end_matches("/prompt").to_owned();
                log_line(&format!("opencode_v2|turn|sid={sid}|raw={body}"));
                if sid.starts_with("postrun-") {
                    write_json(&mut s, "404 Not Found", r#"{"error":"postrun stale opencode v2 session"}"#);
                    return;
                }
                let mode = if body.contains("[HOLD_STREAM]") {
                    "hold_stream"
                } else if body.contains("[ERROR_SECRET]") {
                    "error_secret"
                } else {
                    "ok"
                };
                if let Ok(sender) = tx.lock() {
                    let _ = sender.send((sid, mode.to_owned()));
                }
                write_json(&mut s, "200 OK", "{}");
            } else if method == "POST" && path.ends_with("/interrupt") {
                let sid = path.trim_start_matches("/api/session/").trim_end_matches("/interrupt").to_owned();
                if let Ok(sender) = tx.lock() {
                    let _ = sender.send((sid, "interrupt".to_owned()));
                }
                write_json(&mut s, "200 OK", r#"{"interrupted":true}"#);
            } else if method == "GET" && path.starts_with("/api/session/") {
                let sid = path.trim_start_matches("/api/session/");
                if sid.starts_with("corrupt-") {
                    write_json(&mut s, "404 Not Found", r#"{"error":"missing session"}"#);
                } else {
                    write_json(&mut s, "200 OK", &format!(r#"{{"data":{{"id":"{sid}"}}}}"#));
                }
            } else {
                write_json(&mut s, "200 OK", "{}");
            }
        });
    }
}
"##;

pub const MOCK_OPENCODE_V1_SRC: &str = r##"
fn run_opencode_v1() {
    let Ok(listener) = TcpListener::bind("127.0.0.1:0") else { std::process::exit(1); };
    let Ok(addr) = listener.local_addr() else { std::process::exit(1); };
    emit(&mut io::stdout(), &format!("opencode server listening on http://127.0.0.1:{}", addr.port()));
    let (tx, rx) = mpsc::channel::<(String, String)>();
    let (rx, tx) = (Arc::new(Mutex::new(Some(rx))), Arc::new(Mutex::new(tx)));
    for stream in listener.incoming().flatten() {
        let (rx, tx) = (Arc::clone(&rx), Arc::clone(&tx));
        std::thread::spawn(move || {
            let mut s = stream;
            let Some((method, path, body)) = read_http(&mut s) else { return };
            if path == "/api/info" || path == "/api/server/info" {
                write_json(&mut s, "404 Not Found", r#"{"error":"not v2"}"#);
            } else if path == "/global/health" {
                write_json(&mut s, "200 OK", r#"{"healthy":true,"version":"1.5.0"}"#);
            } else if method == "POST" && path == "/session" {
                let action = if body.contains("\"allow\"") {
                    "allow"
                } else if body.contains("\"ask\"") {
                    "ask"
                } else {
                    "deny"
                };
                let sid = next_id(&format!("oc1-{action}"));
                let resp = format!(
                    r#"{{"id":"{sid}","permission":[{{"permission":"*","pattern":"*","action":"{action}"}}]}}"#
                );
                write_json(&mut s, "200 OK", &resp);
            } else if method == "GET" && path == "/event" {
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n");
                let _ = s.flush();
                let Some(r) = rx.lock().ok().and_then(|mut g| g.take()) else { return };
                let mut _keepalive = None;
                while let Ok((sid, mode)) = r.recv() {
                    if mode == "abort" {
                        return;
                    }
                    if mode == "hold_stream" {
                        let ev = format!(
                            "data: {{\"type\":\"message.part.updated\",\"properties\":{{\"part\":{{\"id\":\"p1\",\"sessionID\":\"{sid}\",\"type\":\"text\",\"text\":\"streaming-live\"}}}}}}\n\n"
                        );
                        let _ = s.write_all(ev.as_bytes());
                        let _ = s.flush();
                        _keepalive = signal_ready();
                        continue;
                    }
                    if mode == "error_secret" {
                        let msg = secret_err("opencode_v1", false);
                        let _ = writeln!(io::stderr(), "opencode v1 stderr Bearer sk-secret123456 {msg}");
                        let ev = format!(
                            "data: {{\"type\":\"session.error\",\"properties\":{{\"sessionID\":\"{sid}\",\"error\":{{\"message\":\"{msg}\"}}}}}}\n\n"
                        );
                        let _ = s.write_all(ev.as_bytes());
                        let _ = s.flush();
                        return;
                    }
                    let evs = format!(
                        "data: {{\"type\":\"message.part.updated\",\"properties\":{{\"part\":{{\"id\":\"tp1\",\"sessionID\":\"{sid}\",\"type\":\"tool\",\"tool\":\"read\",\"state\":{{\"status\":\"completed\",\"input\":{{\"p\":\"a\"}},\"output\":\"ok\"}},\"time\":{{\"end\":1}}}}}}}}\n\n\
                         data: {{\"type\":\"message.part.updated\",\"properties\":{{\"part\":{{\"id\":\"p1\",\"sessionID\":\"{sid}\",\"type\":\"text\",\"text\":\"oc1-ok:{sid}\",\"time\":{{\"end\":2}}}}}}}}\n\n\
                         data: {{\"type\":\"session.idle\",\"properties\":{{\"sessionID\":\"{sid}\"}}}}\n\n"
                    );
                    let _ = s.write_all(evs.as_bytes());
                    let _ = s.flush();
                }
            } else if method == "POST" && path.ends_with("/prompt_async") {
                let sid = path.trim_start_matches("/session/").trim_end_matches("/prompt_async").to_owned();
                log_line(&format!("opencode_v1|turn|sid={sid}|raw={body}"));
                if sid.starts_with("postrun-") {
                    write_json(&mut s, "404 Not Found", r#"{"error":"postrun stale v1 session"}"#);
                    return;
                }
                let mode = if body.contains("[HOLD_STREAM]") {
                    "hold_stream"
                } else if body.contains("[ERROR_SECRET]") {
                    "error_secret"
                } else {
                    "ok"
                };
                if let Ok(sender) = tx.lock() {
                    let _ = sender.send((sid, mode.to_owned()));
                }
                write_json(&mut s, "204 No Content", "");
            } else if method == "POST" && path.ends_with("/message") {
                let sid = path.trim_start_matches("/session/").trim_end_matches("/message");
                if sid.starts_with("postrun-") {
                    write_json(&mut s, "404 Not Found", r#"{"error":"postrun stale v1 message"}"#);
                } else {
                    let msg = format!(
                        r#"{{"info":{{"id":"m1","role":"assistant","sessionID":"{sid}","time":{{"completed":2}}}},"parts":[{{"id":"p1","type":"text","text":"oc1-ok:{sid}"}}]}}"#
                    );
                    write_json(&mut s, "200 OK", &msg);
                }
            } else if method == "GET" && path.ends_with("/message") {
                let sid = path.trim_start_matches("/session/").trim_end_matches("/message");
                let msg = format!(
                    r#"[{{"info":{{"id":"m1","role":"assistant","sessionID":"{sid}","time":{{"completed":2}}}},"parts":[{{"id":"p1","type":"text","text":"oc1-ok:{sid}"}}]}}]"#
                );
                write_json(&mut s, "200 OK", &msg);
            } else if method == "POST" && path.ends_with("/abort") {
                let sid = path.trim_start_matches("/session/").trim_end_matches("/abort").to_owned();
                if let Ok(sender) = tx.lock() {
                    let _ = sender.send((sid, "abort".to_owned()));
                }
                write_json(&mut s, "200 OK", "{}");
            } else if method == "PATCH" && path.starts_with("/session/") {
                write_json(&mut s, "405 Method Not Allowed", r#"{"error":"v1 permission patch unsupported"}"#);
            } else if method == "GET" && path.starts_with("/session/") {
                let sid = path.trim_start_matches("/session/");
                if sid.starts_with("corrupt-") {
                    write_json(&mut s, "404 Not Found", r#"{"error":"missing v1 session"}"#);
                } else {
                    let action = if sid.contains("allow") {
                        "allow"
                    } else if sid.contains("ask") {
                        "ask"
                    } else {
                        "deny"
                    };
                    let resp = format!(
                        r#"{{"id":"{sid}","permission":[{{"permission":"*","pattern":"*","action":"{action}"}}]}}"#
                    );
                    write_json(&mut s, "200 OK", &resp);
                }
            } else {
                write_json(&mut s, "200 OK", "{}");
            }
        });
    }
}
"##;
