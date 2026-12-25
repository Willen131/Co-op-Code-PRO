use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use coop_provider_core::{
    ProviderAdapterEvent as Event, SteerStatus, TurnTerminalSuccessStatus as Status,
};
use coop_provider_cursor::{
    CursorCommand, CursorDriver, CursorOAuth, CursorProviderError, decode_jwt,
    resolve_state_vscdb_path, vscdb_oauth::read_tokens,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn make_jwt(sub: &str, exp: u64) -> String {
    let payload = URL_SAFE_NO_PAD.encode(json!({"sub": sub, "exp": exp}).to_string());
    format!("e30.{payload}.c2ln")
}

struct TempDb {
    dir: PathBuf,
    path: PathBuf,
}

impl TempDb {
    fn new(access: &str, refresh: Option<&str>) -> TestResult<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "coop-golden-cursor-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir)?;
        let path = dir.join("state.vscdb");
        let conn = Connection::open(&path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE ItemTable(key TEXT PRIMARY KEY, value BLOB);
             INSERT INTO ItemTable VALUES ('cursorAuth/cachedEmail', 'golden@example.test');
             INSERT INTO ItemTable VALUES ('unrelated/key', 'preserve-me');",
        )?;
        conn.execute(
            "INSERT INTO ItemTable VALUES ('cursorAuth/accessToken', ?1)",
            [access],
        )?;
        if let Some(tok) = refresh {
            conn.execute(
                "INSERT INTO ItemTable VALUES ('cursorAuth/refreshToken', ?1)",
                [tok],
            )?;
        }
        Ok(Self { dir, path })
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn read_http_request(
    reader: &mut BufReader<tokio::net::TcpStream>,
) -> TestResult<(String, String)> {
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        if reader.read_line(&mut headers).await? == 0 {
            return Err("unexpected EOF reading HTTP headers".into());
        }
    }
    let length = headers
        .to_ascii_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map(str::trim)
        .ok_or("missing content-length header")?
        .parse::<usize>()?;
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).await?;
    Ok((headers, String::from_utf8(body)?))
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    body: &Value,
) -> TestResult {
    let text = body.to_string();
    let location = if status == 307 {
        "Location: /redirect\r\n"
    } else {
        ""
    };
    let raw = format!(
        "HTTP/1.1 {status} Mock\r\n{location}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(raw.as_bytes()).await?;
    Ok(())
}

#[test]
fn golden_cursor_command_ndjson_roundtrip() -> TestResult {
    let cmds = [
        CursorCommand::Open {
            operation: "create".into(),
            agent_id: None,
            options: json!({"model": "claude-sonnet-4"}),
        },
        CursorCommand::Start {
            message: json!({"role": "user", "text": "hello"}),
            options: json!({"mode": "agent"}),
        },
        CursorCommand::Resume { options: json!({}) },
        CursorCommand::Steer {
            run_id: "run-1".into(),
            text: "line1\nline2".into(),
        },
        CursorCommand::Cancel {
            run_id: "run-1".into(),
        },
        CursorCommand::Rewind {
            agent_id: "agent-1".into(),
            after_run_id: "run-0".into(),
        },
        CursorCommand::Messages {
            agent_id: "agent-1".into(),
        },
        CursorCommand::Close {
            agent_id: "agent-1".into(),
        },
    ];
    let tags = [
        "agent.open",
        "run.start",
        "run.resume",
        "run.steer",
        "run.cancel",
        "agent.rewind",
        "agent.messages.list",
        "agent.close",
    ];
    for (cmd, expected_tag) in cmds.iter().zip(tags) {
        let line = cmd.encode_ndjson()?;
        assert!(line.ends_with('\n'));
        assert_eq!(line.lines().count(), 1);
        let parsed: Value = serde_json::from_str(&line)?;
        assert_eq!(parsed["type"], expected_tag);
        let back: CursorCommand = serde_json::from_value(parsed)?;
        assert_eq!(back.encode_ndjson()?, line);
    }
    let open_json: Value = serde_json::from_str(&cmds[0].encode_ndjson()?)?;
    assert!(open_json.get("agentId").is_none());
    Ok(())
}

#[test]
fn golden_cursor_session_ndjson_replay_deltas_shell_and_steer() -> TestResult {
    let driver = CursorDriver::new();
    let lines = [
        json!({"type":"protocolLog","event":{"direction":"incoming","stage":"decoded","payload":{"type":"agent.opened","agentId":"agent-g1","threadId":"thread-g1"}}}),
        json!({"type":"run.started","runId":"run-1","agentId":"agent-g1"}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"thinking-delta","text":"Check "}}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"thinking-delta","delta":"files"}}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"thinking-completed"}}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"text-delta","text":"Running "}}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"text-delta","text":"tests"}}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"tool-call-started","callId":"sh-1","toolCall":{"type":"shell"}}}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"shell-output-delta","event":{"case":"stdout","toolCallId":"sh-1","value":{"data":"ok\n"}}}}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"shell-output-delta","event":{"case":"stderr","toolCallId":"sh-1","value":{"data":"warn\n"}}}}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"shell-output-delta","event":{"case":"ignored","toolCallId":"sh-1","value":{"data":"drop"}}}}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"tool-call-completed","callId":"sh-1","toolCall":{"type":"shell","result":{"status":"ok","value":{"exitCode":2}}}}}),
        json!({"type":"run.steered","runId":"run-1","outcome":"complete_delivered","messageId":"steer-1"}),
        json!({"type":"run.steered","runId":"run-1","outcome":"revert_to_followup","messageId":"steer-2"}),
        json!({"type":"interaction.update","runId":"run-1","update":{"type":"step-completed","usage":{"inputTokens":10,"outputTokens":5}}}),
        json!({"type":"run.completed","runId":"run-1","result":{"id":"run-1","status":"finished"}}),
    ];
    let mut events = Vec::new();
    for line in &lines {
        events.extend(driver.decode_line(&line.to_string())?);
    }
    assert!(events.iter().any(|e| matches!(
        e, Event::TurnItemUpdated { turn_item, .. }
            if turn_item["type"] == "reasoning" && turn_item["text"] == "Check files" && turn_item["status"] == "completed"
    )));
    assert!(events.iter().any(|e| matches!(
        e, Event::MessageUpdated { message, .. }
            if message["text"] == "Running tests" && message["streaming"] == false
    )));
    let shell_chunks: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            Event::CommandOutputDelta { chunk, .. } => Some(chunk.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(shell_chunks, vec!["ok\n", "warn\n"]);
    assert!(events.iter().any(|e| matches!(
        e, Event::TurnItemUpdated { turn_item, .. }
            if turn_item["id"] == "sh-1" && turn_item["type"] == "command_execution" && turn_item["status"] == "failed"
    )));
    assert!(events.iter().any(|e| matches!(
        e, Event::SteerUpdated { status: SteerStatus::Completed, message_id, .. } if message_id.as_str() == "steer-1"
    )));
    assert!(events.iter().any(|e| matches!(
        e, Event::SteerUpdated { status: SteerStatus::Cancelled, message_id, .. } if message_id.as_str() == "steer-2"
    )));
    assert!(matches!(
        events.last(),
        Some(Event::TurnTerminalCompleted { status: Status::Completed, .. })
    ));

    let err = driver.decode_line(
        &json!({"type":"interaction.update","runId":"run-stale","update":{"type":"text-delta","text":"x"}}).to_string(),
    );
    assert!(err.is_err());

    let cancel_events = [
        driver.decode_line(&json!({"type":"run.started","runId":"run-2"}).to_string())?,
        driver.decode_line(
            &json!({"type":"run.completed","runId":"run-2","result":{"status":"cancelled"}}).to_string(),
        )?,
    ];
    assert!(matches!(
        cancel_events[1].as_slice(),
        [Event::TurnTerminalCompleted { status: Status::Cancelled, .. }]
    ));

    driver.decode_line(&json!({"type":"agent.resumed","agentId":"agent-g1"}).to_string())?;
    driver.decode_line(&json!({"type":"run.started","runId":"run-3"}).to_string())?;
    let fail_events = driver.decode_line(
        &json!({"type":"run.completed","runId":"run-3","result":{"status":"error","error":{"message":"boom","code":"E_FAIL"}}}).to_string(),
    )?;
    assert!(matches!(
        fail_events.as_slice(),
        [Event::TurnTerminalFailed { failure, .. }]
            if failure.message == "boom" && failure.code.as_deref() == Some("E_FAIL")
    ));
    assert!(driver.decode_line("   ").map(|v| v.is_empty())?);
    Ok(())
}

#[tokio::test]
async fn golden_vscdb_expired_jwt_silent_oauth_refresh_and_atomic_writeback() -> TestResult {
    let expired = make_jwt("acct-sub-1", 100);
    let claims = decode_jwt(&expired)?;
    assert!(claims.is_expiring(40, 60));
    assert!(!claims.is_expiring(39, 60));

    let db = TempDb::new(&expired, Some("old+refresh"))?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/oauth/token", listener.local_addr()?);
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let rotated_access = make_jwt("acct-sub-1", 4_102_444_800);
    let access_srv = rotated_access.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        hits_srv.fetch_add(1, Ordering::SeqCst);
        let mut reader = BufReader::new(stream);
        let (headers, body) = read_http_request(&mut reader).await?;
        assert!(headers.starts_with("POST /oauth/token "));
        assert_eq!(body, "grant_type=refresh_token&refresh_token=old%2Brefresh");
        write_http_response(
            reader.get_mut(),
            200,
            &json!({"access_token": access_srv, "refresh_token": "rotated-refresh"}),
        )
        .await
    });

    let oauth = CursorOAuth::new(&db.path, &endpoint)?;
    let refreshed = oauth.load_or_refresh().await?;
    server.await??;
    assert_eq!(refreshed.access_token, rotated_access);
    assert_eq!(refreshed.refresh_token.as_deref(), Some("rotated-refresh"));

    let check_conn = Connection::open(&db.path)?;
    let unrelated: String = check_conn.query_row(
        "SELECT CAST(value AS TEXT) FROM ItemTable WHERE key = 'unrelated/key'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(unrelated, "preserve-me");
    let persisted = read_tokens(&db.path)?;
    assert_eq!(persisted.access_token, rotated_access);
    assert_eq!(persisted.refresh_token.as_deref(), Some("rotated-refresh"));
    assert_eq!(persisted.cached_email.as_deref(), Some("golden@example.test"));

    let cached = oauth.load_or_refresh().await?;
    assert!(cached == persisted);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn golden_vscdb_concurrent_rotation_conflict_aborts_writeback() -> TestResult {
    let db = TempDb::new(&make_jwt("acct-sub-2", 1), Some("initial-refresh"))?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/oauth/token", listener.local_addr()?);
    let in_flight = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let in_flight_srv = Arc::clone(&in_flight);
    let release_srv = Arc::clone(&release);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let mut reader = BufReader::new(stream);
        let _ = read_http_request(&mut reader).await?;
        in_flight_srv.notify_one();
        release_srv.notified().await;
        write_http_response(
            reader.get_mut(),
            200,
            &json!({"access_token": make_jwt("acct-sub-2", 4_102_444_800), "refresh_token": "stale-server"}),
        )
        .await
    });

    let oauth = CursorOAuth::new(&db.path, &endpoint)?;
    let path_for_ide = db.path.clone();
    let racer = tokio::spawn(async move {
        in_flight.notified().await;
        let conn = Connection::open(&path_for_ide)?;
        conn.execute(
            "INSERT OR REPLACE INTO ItemTable(key, value) VALUES ('cursorAuth/refreshToken', 'ide-rotated')",
            [],
        )?;
        release.notify_one();
        Ok::<(), rusqlite::Error>(())
    });

    let outcome = oauth.load_or_refresh().await;
    racer.await??;
    server.await??;
    assert!(matches!(outcome, Err(CursorProviderError::ConcurrentChange)));
    assert_eq!(
        read_tokens(&db.path)?.refresh_token.as_deref(),
        Some("ide-rotated")
    );
    Ok(())
}

#[tokio::test]
async fn golden_vscdb_invalid_refresh_responses_preserve_database() -> TestResult {
    let db = TempDb::new(&make_jwt("acct-sub-3", 1), Some("keep-refresh"))?;
    let before = read_tokens(&db.path)?;
    let cases = [
        (307u16, json!({"access_token": make_jwt("acct-sub-3", 4_102_444_800)})),
        (200u16, json!({"access_token": make_jwt("wrong-sub", 4_102_444_800)})),
        (200u16, json!({"access_token": make_jwt("acct-sub-3", 50)})),
        (200u16, json!({"access_token": make_jwt("acct-sub-3", 4_102_444_800), "refresh_token": "   "})),
    ];
    for (status, body) in cases {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let oauth = CursorOAuth::new(&db.path, &format!("http://{}/token", listener.local_addr()?))?;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await?;
            let mut reader = BufReader::new(stream);
            let _ = read_http_request(&mut reader).await?;
            write_http_response(reader.get_mut(), status, &body).await
        });
        let err = oauth.load_or_refresh().await;
        server.await??;
        if status == 307 {
            assert!(matches!(err, Err(CursorProviderError::Usage { status: 307 })));
        } else {
            assert!(matches!(err, Err(CursorProviderError::Credentials { .. })));
        }
        assert!(read_tokens(&db.path)? == before);
    }

    let no_refresh_db = TempDb::new(&make_jwt("acct-sub-4", 1), None)?;
    let oauth = CursorOAuth::new(&no_refresh_db.path, "http://127.0.0.1:1/token")?;
    assert!(matches!(
        oauth.load_or_refresh().await,
        Err(CursorProviderError::Credentials { .. })
    ));

    let custom = PathBuf::from("custom-cursor/state.vscdb");
    assert_eq!(resolve_state_vscdb_path(Some(&custom))?, custom);
    if let Ok(default_path) = resolve_state_vscdb_path(None) {
        assert!(default_path.ends_with("Cursor/User/globalStorage/state.vscdb"));
    }
    Ok(())
}
