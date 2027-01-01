use super::*;
use serde_json::json;

fn request(session: &mut Session, action: &str) -> Option<Action> {
    session.accept(&json!({"action":action,"key":session.key}).to_string())
}

#[test]
fn rescue_assets_contain_one_inline_page_no_application_bridge() -> Result<(), TrayWindowError> {
    let session = Session::new();
    let assets = session.assets()?;
    assert_eq!(assets.len(), 1);
    for path in [
        "/",
        "/index.html",
        "/api",
        "/assets/app.js",
        "/offline.html",
    ] {
        assert_eq!(assets.serve_request(path, None).status, 404);
    }
    let page = assets.serve_request(PAGE, None);
    assert_eq!(page.status, 200);
    assert!(
        page.header("Content-Type")
            .is_some_and(|v| v.starts_with("text/html"))
    );
    let html = String::from_utf8_lossy(&page.body);
    for forbidden in [
        "desktopBridge",
        "__COOP_BOOT__",
        "innerHTML",
        "eval(",
        "src=",
        "href=",
        "unsafe-inline",
        "__SESSION__",
        "__NONCE__",
        "__URL__",
    ] {
        assert!(!html.contains(forbidden), "{forbidden}");
    }
    for required in [
        "default-src 'none'",
        "connect-src 'none'",
        "base-uri 'none'",
        "form-action 'none'",
        "event.isTrusted",
        r#"location.href !== "http://coop-code.localhost/offline-rescue.html""#,
        "window !== top",
        "event.preventDefault()",
    ] {
        assert!(html.contains(required), "{required}");
    }
    assert!(html.contains(&session.key));
    let nonce = html
        .split("script-src 'nonce-")
        .nth(1)
        .and_then(|tail| tail.split('\'').next())
        .unwrap_or_default();
    assert_eq!(nonce.len(), 32);
    assert!(html.contains(&format!("<script nonce=\"{nonce}\">")));
    assert!(html.contains(&format!("<style nonce=\"{nonce}\">")));
    assert!(!html.contains(&Session::new().key));
    Ok(())
}

#[test]
fn rescue_rejects_cross_session_replays_extra_fields_and_injected_commands() {
    let mut session = Session::new();
    let key = session.key.clone();
    assert_eq!(request(&mut session, "restore"), None);
    assert_eq!(request(&mut session, "ready"), Some(Action::Ready));
    assert_eq!(request(&mut session, "ready"), None);
    for raw in [
        json!({"action":"folder","key":Session::new().key}).to_string(),
        json!({"key":key,"action":"folder","path":"C:/outside"}).to_string(),
        json!({"key":key,"action":"retry","args":["--server-bin","other"]}).to_string(),
        json!({"key":key,"action":"restore","confirmed":true}).to_string(),
        json!({"key":key,"action":{"restore":null}}).to_string(),
        json!({"key":key,"action":"retry\ncmd.exe"}).to_string(),
        json!({"key":key,"action":"openExternal"}).to_string(),
        json!([key, "retry"]).to_string(),
        format!(r#"{{"key":"{key}","action":"logs","action":"restore"}}"#),
        format!(r#"{{"key":"{key}","action":"restore"}}{{}}"#),
        "x".repeat(1000),
    ] {
        assert_eq!(session.accept(&raw), None);
    }
    for (name, expected) in [
        ("logs", Action::Logs),
        ("folder", Action::Folder),
        ("retry", Action::Retry),
        ("restore", Action::Restore),
        ("close", Action::Close),
    ] {
        assert_eq!(request(&mut session, name), Some(expected));
    }
    session.restored = true;
    assert_eq!(request(&mut session, "restore"), None);
    assert_eq!(request(&mut session, "retry"), Some(Action::Retry));
}

#[test]
fn rescue_log_retains_known_diagnostics_without_rendering_untrusted_text() {
    let detail = "readiness check failed: coop-server exited before ServerReady\nLast startup stage: sqlite_migration (seq 2, pid 88, exit Some(78))\nServer output:\nAuthorization: Bearer hello\npassword=needle\nC:\\Users\\test\n<img onerror=alert(1)>\nhttps://token@example.invalid\n数据库未打开\ndatabase is locked\n";
    let safe = log::redacted("Failed", detail);
    for retained in [
        "Stage: sqlite_migration",
        "Exit: 78",
        "Server exited before ready",
        "Database locked",
    ] {
        assert!(safe.contains(retained), "{safe}");
    }
    for omitted in [
        "hello",
        "needle",
        "Users",
        "img",
        "token",
        "example",
        "数据库",
        "pid",
    ] {
        assert!(!safe.contains(omitted));
    }
    let noisy = format!(
        "os error 2)\nLast startup stage: secretXYZ (seq 2, exit Some(x))\nServer output:\n{}disk is full",
        "secret\n".repeat(100_000)
    );
    let safe = log::redacted("Startup", &noisy);
    assert!(safe.contains("32  Disk full"));
    assert!(safe.len() < 2048 && !safe.contains("secret") && !safe.contains("Exit:"));
}

#[test]
fn rescue_folder_only_resolves_a_local_directory_as_one_filename()
-> Result<(), Box<dyn std::error::Error>> {
    use coop_primitives::paths::strip_win32_verbatim_prefix;
    let home = crate::tests::TempHome::new("rescue, space & data");
    std::fs::create_dir_all(&home.0)?;
    let folder = local_folder(&home.0).ok_or("missing directory")?;
    assert_eq!(folder.last(), Some(&0));
    assert_eq!(
        String::from_utf16(&folder[..folder.len() - 1])?,
        strip_win32_verbatim_prefix(home.0.canonicalize()?.to_str().ok_or("invalid path")?),
    );
    let file = home.0.join("readme.txt");
    std::fs::write(&file, b"test")?;
    assert!(local_folder(&file).is_none());
    assert!(local_folder(&home.0.join("missing")).is_none());
    assert!(local_folder(Path::new("https://example.invalid/")).is_none());
    assert!(local_folder(Path::new("shell:AppsFolder")).is_none());
    Ok(())
}

#[test]
fn rescue_restore_missing_database_is_non_destructive() -> Result<(), Box<dyn std::error::Error>> {
    let home = crate::tests::TempHome::new("offline-rescue-missing");
    std::fs::create_dir_all(&home.0)?;
    let marker = home.0.join("marker");
    std::fs::write(&marker, b"untouched")?;
    let mut view = NativePlatformWebViewHooks::create_initial(false, None, None)?;
    assert_eq!(restore(&mut view, &home.0)?, Some(false));
    assert_eq!(std::fs::read(&marker)?, b"untouched");
    assert!(!home.0.join("userdata/statev2.sqlite").exists());
    Ok(())
}

#[test]
fn rescue_worker_respects_live_owner_and_restores_selected_backup()
-> Result<(), Box<dyn std::error::Error>> {
    use coop_sqlite::{SqliteKernel, owner_lock::SqliteOwnerLock};
    use rusqlite::Connection;

    let home = crate::tests::TempHome::new("offline-rescue-restore");
    let dir = home.0.join("userdata");
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("statev2.sqlite");
    Connection::open(&db)?
        .execute_batch("CREATE TABLE notes(n INTEGER); INSERT INTO notes VALUES(1)")?;
    SqliteKernel::open(&db)?.shutdown()?;
    Connection::open(&db)?
        .execute_batch("UPDATE coop_upgrade SET version='old'; UPDATE notes SET n=7")?;
    SqliteKernel::open(&db)?.shutdown()?;
    Connection::open(&db)?.execute("UPDATE notes SET n=10", [])?;
    let read =
        || Connection::open(&db)?.query_row("SELECT n FROM notes", [], |row| row.get::<_, i64>(0));
    let mut view = NativePlatformWebViewHooks::create_initial(false, None, None)?;
    let owner = SqliteOwnerLock::acquire(&dir)?;
    assert_eq!(restore(&mut view, &home.0)?, Some(false));
    assert_eq!(read()?, 10);
    drop(owner);
    assert_eq!(restore(&mut view, &home.0)?, Some(true));
    assert_eq!(read()?, 7);
    Ok(())
}
