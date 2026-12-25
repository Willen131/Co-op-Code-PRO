use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use coop_provider_core::{
    ProviderAdapterEvent as Event, ProviderDriver, TurnTerminalSuccessStatus,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

use crate::{
    CursorClient, CursorCommand, CursorCredentials, CursorDriver, CursorOAuth, CursorProviderError,
    decode_jwt, vscdb_oauth::read_tokens,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn jwt(sub: &str, exp: u64) -> String {
    let payload = URL_SAFE_NO_PAD.encode(json!({"sub":sub, "exp":exp}).to_string());
    format!("e30.{payload}.c2ln")
}

struct TestDb(PathBuf);

impl TestDb {
    fn new() -> TestResult<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join(format!(
                "cursor-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir(&directory)?;
        let db = Self(directory.join("state.vscdb"));
        let conn = Connection::open(&db.0)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
            CREATE TABLE ItemTable(key TEXT PRIMARY KEY, value BLOB);
            INSERT INTO ItemTable VALUES ('cursorAuth/refreshToken', 'old+token'),
                ('cursorAuth/cachedEmail', 'demo@example.test'), ('unrelated', 'keep');",
        )?;
        conn.execute(
            "INSERT INTO ItemTable VALUES ('cursorAuth/accessToken', ?)",
            [jwt("test", 1)],
        )?;
        Ok(db)
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
        let _ = fs::remove_file(self.0.with_extension("vscdb-wal"));
        let _ = fs::remove_file(self.0.with_extension("vscdb-shm"));
        if let Some(directory) = self.0.parent() {
            let _ = fs::remove_dir(directory);
        }
    }
}

async fn serve(
    listener: TcpListener,
    count: usize,
    respond: impl Fn(&str, &str) -> TestResult<(u16, Value)>,
) -> TestResult {
    for _ in 0..count {
        let (stream, _) = listener.accept().await?;
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            if reader.read_line(&mut headers).await? == 0 {
                return Err("unexpected EOF".into());
            }
        }
        let lower = headers.to_ascii_lowercase();
        let length = lower
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .ok_or("missing content-length")?
            .parse::<usize>()?;
        let mut body = vec![0; length];
        reader.read_exact(&mut body).await?;
        let (status, reply) = respond(&headers, std::str::from_utf8(&body)?)?;
        let body = reply.to_string();
        let location = if status == 307 {
            "Location: /redirect\r\n"
        } else {
            ""
        };
        let response = format!(
            "HTTP/1.1 {status} Mock\r\n{location}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        reader.get_mut().write_all(response.as_bytes()).await?;
    }
    Ok(())
}

#[tokio::test]
async fn expired_token_is_refreshed_once_and_rotated_atomically() -> TestResult {
    let db = TestDb::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/token", listener.local_addr()?);
    let server = tokio::spawn(serve(listener, 1, |headers, body| {
        assert!(headers.starts_with("POST /token "));
        assert_eq!(body, "grant_type=refresh_token&refresh_token=old%2Btoken");
        Ok((
            200,
            json!({"access_token":jwt("test", 4102444800), "refresh_token":"rotated"}),
        ))
    }));
    let oauth = CursorOAuth::new(&db.0, &url)?;
    let (first, second) = tokio::try_join!(oauth.load_or_refresh(), oauth.load_or_refresh())?;
    server.await??;
    let saved = read_tokens(&db.0)?;
    assert!(first == second && saved == first);
    assert_eq!(saved.cached_email.as_deref(), Some("demo@example.test"));
    assert_eq!(saved.access_token, jwt("test", 4102444800));
    assert_eq!(saved.refresh_token.as_deref(), Some("rotated"));
    Ok(())
}

#[tokio::test]
async fn failed_rotation_rolls_back_and_a_new_ide_login_wins() -> TestResult {
    let db = TestDb::new()?;
    let before = read_tokens(&db.0)?;
    let conn = Connection::open(&db.0)?;
    conn.execute_batch(
        "CREATE TRIGGER fail_rotation BEFORE INSERT ON ItemTable
        WHEN NEW.key='cursorAuth/refreshToken' BEGIN SELECT RAISE(ABORT, 'reject'); END;",
    )?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let oauth = CursorOAuth::new(&db.0, &format!("http://{}/token", listener.local_addr()?))?;
    let path = db.0.clone();
    let server = tokio::spawn(serve(listener, 2, move |_, _| {
        let concurrent = Connection::open(&path)?;
        if concurrent.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='trigger'",
            [],
            |r| r.get::<_, u32>(0),
        )? == 0
        {
            concurrent.execute(
                "UPDATE ItemTable SET value=? WHERE key='cursorAuth/accessToken'",
                [jwt("another", 4102444800)],
            )?;
        }
        Ok((
            200,
            json!({"accessToken":jwt("test", 4102444800), "refreshToken":"new"}),
        ))
    }));
    assert!(matches!(
        oauth.load_or_refresh().await,
        Err(CursorProviderError::Database(_))
    ));
    assert!(read_tokens(&db.0)? == before);
    conn.execute_batch("DROP TRIGGER fail_rotation")?;
    assert!(matches!(
        oauth.load_or_refresh().await,
        Err(CursorProviderError::ConcurrentChange)
    ));
    server.await??;
    let saved = read_tokens(&db.0)?;
    assert_eq!(saved.access_token, jwt("another", 4102444800));
    assert_eq!(saved.refresh_token, before.refresh_token);
    Ok(())
}

#[tokio::test]
async fn redirects_and_wrong_accounts_leave_credentials_intact() -> TestResult {
    let db = TestDb::new()?;
    let before = read_tokens(&db.0)?;
    for status in [307, 200] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let oauth = CursorOAuth::new(&db.0, &format!("http://{}/token", listener.local_addr()?))?;
        let server = tokio::spawn(serve(listener, 1, move |_, _| {
            Ok((status, json!({"access_token":jwt("different", 4102444800)})))
        }));
        let result = oauth.load_or_refresh().await;
        server.await??;
        if status == 307 {
            assert!(matches!(
                result,
                Err(CursorProviderError::Usage { status: 307 })
            ));
        } else {
            assert!(matches!(
                result,
                Err(CursorProviderError::Credentials { .. })
            ));
        }
        assert!(read_tokens(&db.0)? == before);
    }
    Ok(())
}

#[test]
fn expiry_boundaries_and_optional_fields() -> TestResult {
    let claims = decode_jwt(&jwt("test", 100))?;
    assert!(claims.is_expiring(40, 60));
    assert!(!claims.is_expiring(39, 60));
    assert!(decode_jwt(&jwt("", 100)).is_err());
    assert!(decode_jwt("bad").is_err());
    let data = json!({"version":1,"apiKey":"test","backendUrl":"https://api2.cursor.sh",
        "createdAtMs":50,"apiKeyExpiresAtMs":100});
    let creds = CursorCredentials::from_json(&serde_json::to_vec(&data)?)?;
    assert!(creds.is_valid_at(99));
    assert!(!creds.is_valid_at(100));
    assert_eq!(serde_json::to_value(&creds)?, data);
    Ok(())
}

#[tokio::test]
async fn exchange_key_and_read_personal_and_team_usage() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let client = CursorClient::with_endpoint(&format!("http://{}", listener.local_addr()?))?;
    let server = tokio::spawn(serve(listener, 5, |headers, body| {
        let token = jwt("demo", 4102444800);
        let request: Value = serde_json::from_str(body)?;
        if headers.starts_with("POST /auth/exchange_user_api_key ") {
            assert!(headers.contains("authorization: Bearer demo-key\r\n"));
            assert_eq!(request, json!({}));
            return Ok((200, json!({"accessToken":token})));
        }
        assert!(headers.contains(&format!("authorization: Bearer {token}\r\n")));
        assert!(headers.contains("connect-protocol-version: 1\r\n"));
        let method = headers
            .strip_prefix("POST /aiserver.v1.DashboardService/")
            .and_then(|s| s.split_once(' '))
            .ok_or("invalid RPC")?
            .0;
        let response = match method {
            "GetTeams" => json!({"teams":[{"id":7},{"id":7}]}),
            "GetMe" => json!({"userId":9}),
            "GetFilteredUsageEvents" => {
                assert_eq!(request["startDate"], "5");
                assert_eq!(request["endDate"], "10");
                assert_eq!(request["pageSize"], 1000);
                assert_eq!(request["page"], 1);
                if request.get("teamId").is_some() {
                    assert_eq!(request["teamId"], 7);
                    assert_eq!(request["userId"], 9);
                } else {
                    assert!(request.get("userId").is_none());
                }
                json!({"totalUsageEventsCount":1, "usageEventsDisplay":[{"timestamp":6}]})
            }
            _ => return Err("unexpected endpoint".into()),
        };
        Ok((200, response))
    }));
    let token = client.exchange_api_key("demo-key").await?;
    let result = client.usage(&token, 5, 10).await?;
    server.await??;
    assert_eq!(result.scopes.len(), 2);
    assert_eq!(result.scopes[0].team_id, None);
    assert_eq!(result.scopes[1].team_id, Some(7));
    assert_eq!(result.scopes[1].events, [json!({"timestamp":6})]);
    Ok(())
}

#[test]
fn session_ndjson_keeps_runs_and_shell_output_separate() -> TestResult {
    let line = CursorCommand::Steer {
        run_id: "run".into(),
        text: "one\ntwo".into(),
    }
    .encode_ndjson()?;
    assert_eq!(line.lines().count(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&line)?,
        json!({"type":"run.steer","runId":"run","text":"one\ntwo"})
    );
    let driver = CursorDriver::new();
    driver.decode_line(r#"{"type":"agent.opened","agentId":"agent","threadId":"app"}"#)?;
    driver.decode_line(r#"{"type":"run.started","runId":"run","agentId":"agent"}"#)?;
    let send = |update: Value| {
        driver.normalize_raw_frame(&json!({
            "type":"interaction.update","runId":"run","update":update
        }))
    };
    send(json!({"type":"thinking-delta","text":"reason"}))?;
    send(json!({"type":"text-delta","text":"ha"}))?;
    let text = send(json!({"type":"text-delta","text":"i"}))?;
    assert!(matches!(&text[0], Event::MessageUpdated {message,..} if message["text"] == "hai"));
    send(json!({"type":"tool-call-started","callId":"c","toolCall":{"type":"shell"}}))?;
    let output = send(json!({"type":"shell-output-delta",
        "event":{"case":"stdout","toolCallId":"c","value":{"data":"ok"}}}))?;
    assert!(
        matches!(&output[0], Event::CommandOutputDelta {thread_id,item_id,chunk,..}
        if thread_id.as_str() == "app" && item_id.as_str() == "c" && chunk == "ok")
    );
    let end = send(json!({"type":"tool-call-completed","callId":"c",
        "toolCall":{"type":"shell","result":{"status":"success","value":{"exitCode":1}}}}))?;
    assert!(
        matches!(&end[0], Event::TurnItemUpdated {turn_item,..} if turn_item["status"] == "failed")
    );
    assert!(send(json!({"type":"turn-ended"}))?.is_empty());
    let terminal = driver
        .decode_line(r#"{"type":"run.completed","result":{"id":"run","status":"cancelled"}}"#)?;
    assert!(matches!(
        terminal.as_slice(),
        [Event::TurnTerminalCompleted {
            status: TurnTerminalSuccessStatus::Cancelled,
            ..
        }]
    ));
    assert!(send(json!({"type":"text-delta","text":"late"})).is_err());
    Ok(())
}

#[tokio::test]
async fn near_expiry_refresh_preserves_an_unrotated_token() -> TestResult {
    let db = TestDb::new()?;
    let path = crate::resolve_state_vscdb_path(Some(&db.0))?;
    let conn = Connection::open(&path)?;
    let expires = crate::credentials::now()?.as_secs() + 30;
    conn.execute(
        "UPDATE ItemTable SET value=? WHERE key='cursorAuth/accessToken'",
        [jwt("test", expires)],
    )?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let oauth = CursorOAuth::new(&path, &format!("http://{}/token", listener.local_addr()?))?;
    let server = tokio::spawn(serve(listener, 1, |_, _| {
        Ok((200, json!({"access_token":jwt("test", 4102444800)})))
    }));
    let tokens = oauth.load_or_refresh().await?;
    server.await??;
    assert_eq!(tokens.refresh_token.as_deref(), Some("old+token"));
    assert_eq!(tokens.access_token, jwt("test", 4102444800));
    assert!(read_tokens(&path)? == tokens);
    assert_eq!(
        conn.query_row(
            "SELECT value FROM ItemTable WHERE key='unrelated'",
            [],
            |row| row.get::<_, String>(0)
        )?,
        "keep"
    );
    Ok(())
}

#[test]
fn nested_protocol_frames_route_steers_and_reject_stale_results() -> TestResult {
    let driver = CursorDriver::default();
    let send = |payload: Value| {
        driver.normalize_raw_frame(&json!({
        "type":"protocolLog","event":{"direction":"incoming","stage":"decoded","payload":payload}
    }))
    };
    send(json!({"type":"agent.opened","agentId":"agent"}))?;
    send(json!({"type":"run.started","agentId":"agent","runId":"active"}))?;
    let steer =
        send(json!({"type":"run.steered","runId":"active","outcome":"complete_delivered"}))?;
    assert!(matches!(
        &steer[0],
        Event::SteerUpdated {
            status: coop_provider_core::SteerStatus::Completed,
            ..
        }
    ));
    assert!(
        send(json!({"type":"run.completed","result":{"id":"old","status":"finished"}})).is_err()
    );
    let failure = send(
        json!({"type":"run.completed","result":{"id":"active","status":"error",
        "error":{"message":"problem","code":"invalid_request"}}}),
    )?;
    assert!(matches!(&failure[0], Event::TurnTerminalFailed {failure,..}
        if failure.message=="problem" && failure.code.as_deref()==Some("invalid_request")));
    Ok(())
}
