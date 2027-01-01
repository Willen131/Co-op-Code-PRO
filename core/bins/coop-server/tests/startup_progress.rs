//! Startup control-channel compatibility with real takeover and restart.
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn boot(home: &Path, progress: bool) -> TestResult {
    let secret = "0123456789abcdef".repeat(4);
    let mut bootstrap = json!({
        "mode": "desktop", "coopHome": home, "host": "127.0.0.1", "port": 0,
        "desktopBootstrapToken": "startup-test-token",
        "desktopBootstrapSecret": secret,
        "desktopReadinessSecret": secret,
    });
    if progress {
        bootstrap["startupProgress"] = true.into();
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_coop-server"));
    cmd.args(["serve", "--home-dir"])
        .arg(home)
        .args(["--bootstrap-fd", "0", "--no-seed"])
        .current_dir(home)
        .env_clear()
        .env("PATH", home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    for name in [
        "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "COOP_CODE_HOME", "TEMP", "TMP", "TMPDIR",
    ] {
        cmd.env(name, home);
    }
    let mut child = cmd.spawn()?;
    let pid = child.id().ok_or("missing pid")?;
    let mut stdin = child.stdin.take().ok_or("missing stdin")?;
    stdin.write_all(format!("{bootstrap}\n").as_bytes()).await?;
    drop(stdin);
    let mut lines = BufReader::new(child.stdout.take().ok_or("missing stdout")?).lines();
    let mut seq = 0u64;
    let mut heavy_seen = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let line = tokio::time::timeout_at(deadline, lines.next_line())
            .await??
            .ok_or("stdout closed before serverReady")?;
        assert!(!line.contains(&secret));
        assert!(!line.contains("startup-test-token"));
        let frame: Value = serde_json::from_str(&line)?;
        if frame["type"] == "serverReady" {
            break;
        }
        assert!(progress, "legacy bootstrap requires serverReady first");
        seq += 1;
        assert_eq!(frame["type"], "startupProgress");
        assert_eq!(frame["seq"], seq);
        assert_eq!(frame["pid"], pid);
        assert!(frame["stage"].as_str().is_some_and(|s| !s.is_empty()));
        heavy_seen |= frame["heavy"].as_bool().ok_or("missing heavy flag")?;
    }
    child.kill().await?;
    assert_eq!(progress, heavy_seen);
    Ok(())
}

#[tokio::test]
async fn takeover_reports_real_work_only_to_opted_in_supervisor() -> TestResult {
    let since_epoch = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
    let path = std::env::temp_dir().join(format!(
        "coop-startup-{}-{}",
        std::process::id(),
        since_epoch.as_nanos()
    ));
    std::fs::create_dir(&path)?;
    let home = Home(path);
    let data = home.0.join("userdata");
    std::fs::create_dir(&data)?;
    let db = data.join("statev2.sqlite");
    Connection::open(&db)?.execute_batch(
        "CREATE TABLE legacy(payload BLOB); INSERT INTO legacy VALUES(zeroblob(4194304))",
    )?;
    boot(&home.0, true).await?;
    boot(&home.0, false).await?;
    let backup = data.join("statev2.sqlite.pre-rust.bak");
    assert!(backup.is_file());
    for path in [db, backup] {
        let length: i64 = Connection::open(path)?.query_row(
            "SELECT length(payload) FROM legacy",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(length, 4 * 1024 * 1024);
    }
    Ok(())
}
